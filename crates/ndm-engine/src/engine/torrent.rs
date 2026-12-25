//! BitTorrent jobs (a child module of `engine`, so it shares its private state).
//!
//! A torrent job runs like this:
//!
//! 1. *resolving*: add the torrent to the driver; the metadata (file list) is
//!    stored with the job together with the `.torrent` bytes, so a restart never
//!    needs the swarm for it;
//! 2. *transferring*: poll the driver until every selected file is verified;
//! 3. seeding only if the policy says so (default: never; the torrent leaves
//!    the swarm the moment the download finishes);
//! 4. *verifying*: SHA-256 and BLAKE3 of every selected file;
//! 5. *materialising*: each file goes into the content-addressed cache like an
//!    HTTP download, and the receipt is written.
//!
//! Pause, shutdown and a crash all end the same way: the torrent is dropped
//! from the session and the next run re-adds it. The driver checks what is on
//! disk, so only the missing pieces are fetched.

use std::fs::File;
use std::io::Read as _;
use std::net::SocketAddr;
use std::path::Path;
use std::str::FromStr as _;
use std::time::{Duration, Instant};

use base64::Engine as _;
use ndm_store::SourceRecord;
use ndm_torrent::{
    AddRequest, Limits, Phase, Status, TorrentError, TorrentProvider, TorrentSource,
};
use ndm_types::torrent::{ReceiptFile, SeedPolicy, TorrentInfo, TorrentJobState, TorrentReceipt};

use super::torrent_together;
use super::*;
use crate::hasher::DualHasher;

/// How long the metadata of a magnet link may take.
const METADATA_TIMEOUT: Duration = Duration::from_secs(120);
/// How often the driver is polled.
const POLL: Duration = Duration::from_millis(250);
/// How often per-file progress is written to the database.
const CHECKPOINT: Duration = Duration::from_secs(2);

/// The engine's BitTorrent settings (behind a lock in `Inner`).
#[derive(Default)]
pub(super) struct TorrentRt {
    provider: Option<Arc<dyn TorrentProvider>>,
    policy: SeedPolicy,
    limits: Limits,
    /// Info-hashes running right now: one torrent lives in one folder, so a
    /// second job for it waits instead of sharing (and tearing down) the first's.
    active: std::collections::HashSet<String>,
}

/// Releases a torrent's "running" mark however the job ends.
struct ActiveGuard {
    inner: Arc<super::Inner>,
    hash: String,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        lock(&self.inner.torrent).active.remove(&self.hash);
    }
}

/// One selected file to hash.
struct HashJob {
    file: ndm_types::torrent::TorrentFile,
    path: PathBuf,
}

enum HashStop {
    Cancelled,
    Failed(String),
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Engine {
    /// Install the BitTorrent driver (created lazily by the provider). Without
    /// one, torrent jobs fail with a clear message.
    pub fn set_torrent_provider(&self, provider: Arc<dyn TorrentProvider>) {
        let mut rt = lock(&self.inner.torrent);
        provider.set_limits(rt.limits);
        rt.provider = Some(provider);
    }

    /// When to stop seeding finished torrents. Applies to torrents that finish from now on.
    pub fn set_seed_policy(&self, policy: SeedPolicy) {
        lock(&self.inner.torrent).policy = policy;
    }

    /// The session-wide torrent speed limits in force.
    pub fn torrent_limits(&self) -> Limits {
        lock(&self.inner.torrent).limits
    }

    /// Session-wide torrent speed limits.
    pub fn set_torrent_limits(&self, limits: Limits) {
        let mut rt = lock(&self.inner.torrent);
        rt.limits = limits;
        if let Some(p) = &rt.provider {
            p.set_limits(limits);
        }
    }

    /// Stop the BitTorrent session (if one was ever started).
    pub async fn shutdown_torrents(&self) {
        let provider = lock(&self.inner.torrent).provider.clone();
        if let Some(p) = provider {
            p.shutdown().await;
        }
    }

    fn torrent_provider(&self) -> Option<Arc<dyn TorrentProvider>> {
        lock(&self.inner.torrent).provider.clone()
    }

    /// The file list of a torrent, without downloading anything. A magnet link
    /// needs the swarm for it (up to a couple of minutes).
    pub async fn inspect_torrent(&self, source: &Source) -> Result<TorrentInfo, EngineError> {
        let provider = self
            .torrent_provider()
            .ok_or_else(|| EngineError::Torrent("this build has no BitTorrent support".into()))?;
        let (src, peers) = torrent_source(source, None).map_err(EngineError::Torrent)?;
        let driver = provider
            .driver()
            .await
            .map_err(|e| EngineError::Torrent(e.to_string()))?;
        let md = driver
            .inspect(&AddRequest {
                source: src,
                output_dir: PathBuf::new(),
                only_files: None,
                peers,
                metadata_timeout: METADATA_TIMEOUT,
                limits: ndm_torrent::Limits::default(),
            })
            .await
            .map_err(|e| EngineError::Torrent(e.to_string()))?;
        // With no output folder, one file sits in no folder at all.
        ndm_torrent::check_names(&md.info, md.data_root.as_os_str().is_empty())
            .map_err(|e| EngineError::Torrent(e.to_string()))?;
        Ok(md.info)
    }

    /// Read a file of a running torrent; reading waits for what is missing.
    pub async fn torrent_file(
        &self,
        info_hash: &str,
        file: u32,
    ) -> Result<Box<dyn ndm_torrent::FileReader>, EngineError> {
        let driver = self
            .torrent_provider()
            .and_then(|p| p.current())
            .ok_or_else(|| EngineError::Torrent("BitTorrent is not running".into()))?;
        driver
            .read_file(info_hash, file)
            .await
            .map_err(|e| EngineError::Torrent(e.to_string()))
    }

    /// Change which files of a torrent job are downloaded, and with `first` which come
    /// before the others. The job's stored selection changes at once; a running torrent
    /// follows within a poll.
    /// `None` when the file list is not known yet (the job has not resolved).
    pub fn select_torrent_files(
        &self,
        id: JobId,
        files: &[u32],
        first: Option<&[u32]>,
    ) -> Result<Option<TorrentJobState>, EngineError> {
        Ok(self.inner.store.set_torrent_selection(id, files, first)?)
    }

    /// Change the speed caps of a job (`None` = no cap): stored with the job
    /// and applied at once to a running one. For a torrent, `down` and `up`
    /// are its own limits (at least 16 KiB/s); an HTTP job has a download cap only.
    pub async fn set_job_limits(
        &self,
        id: JobId,
        down: Option<u64>,
        up: Option<u64>,
    ) -> Result<(), EngineError> {
        let record = self.inner.store.get_job(id)?;
        let torrent_hash = match &record.request.source {
            Source::Torrent { info_hash, .. } => Some(info_hash.clone()),
            Source::Http { .. } | Source::Hls { .. } => None,
        };
        let limits = Limits {
            down_bps: down.map(|v| u32::try_from(v).unwrap_or(u32::MAX)),
            up_bps: up.map(|v| u32::try_from(v).unwrap_or(u32::MAX)),
        };
        if torrent_hash.is_some() {
            check_torrent_limits(limits)?;
        }
        self.inner.store.set_job_limits(id, down, up)?;
        if let Some(hash) = torrent_hash {
            let current = lock(&self.inner.torrent)
                .provider
                .as_ref()
                .and_then(|p| p.current());
            if let Some(driver) = current {
                // Unknown = the torrent is not running right now: the stored limits apply at the next start.
                match driver.set_torrent_limits(&hash, limits).await {
                    Ok(()) | Err(TorrentError::Unknown(_)) => {}
                    Err(e) => return Err(EngineError::Torrent(e.to_string())),
                }
            }
        } else {
            let live = self
                .inner
                .job_limits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&id)
                .cloned();
            if let Some(l) = live {
                l.set(down);
            }
        }
        Ok(())
    }

    /// Remove a torrent from the session without touching its files (used when
    /// a job is deleted or stopped from outside the run loop).
    pub async fn forget_torrent(&self, info_hash: &str) {
        let current = lock(&self.inner.torrent)
            .provider
            .as_ref()
            .and_then(|p| p.current());
        if let Some(d) = current {
            let _ = d.remove(info_hash, false).await;
        }
    }

    /// Forget what is kept to resume this torrent quickly, unless another job than `id`
    /// is for the same torrent. For a deleted job.
    pub fn forget_torrent_resume(&self, id: JobId, info_hash: &str) {
        let shared = self.inner.store.list_jobs().is_ok_and(|jobs| {
            jobs.iter().any(|j| {
                j.id != id
                    && matches!(&j.request.source, Source::Torrent { info_hash: h, .. } if h == info_hash)
            })
        });
        if !shared && let Some(p) = self.torrent_provider() {
            p.forget(info_hash);
        }
    }

    /// Where a torrent job writes its files.
    fn torrent_output_dir(&self, record: &JobRecord) -> Result<PathBuf, JobError> {
        match &record.request.dest {
            Destination::Dir { path } => Ok(path.clone()),
            Destination::File { .. } => Err(JobError::new(
                ErrorClass::Permanent,
                "a torrent needs a destination folder, not a file name",
            )),
            Destination::CacheOnly => self
                .inner
                .cas
                .as_ref()
                .map(|c| c.tmp_dir().join(format!("torrent-{}", record.id)))
                .ok_or_else(|| {
                    JobError::new(
                        ErrorClass::Permanent,
                        "a cache-only job needs a configured cache",
                    )
                }),
        }
    }

    pub(super) async fn run_torrent_job(
        &self,
        id: JobId,
        record: JobRecord,
        cancel: CancellationToken,
        progress: watch::Sender<Progress>,
    ) -> Result<JobOutcome, EngineError> {
        let store = &self.inner.store;
        let Source::Torrent { info_hash, .. } = &record.request.source else {
            return Err(EngineError::NotRunnable(id, "not a torrent"));
        };
        let info_hash = info_hash.clone();
        if !lock(&self.inner.torrent).active.insert(info_hash.clone()) {
            store.set_state(
                id,
                &JobState::Waiting(ndm_types::WAIT_TORRENT_ACTIVE.into()),
            )?;
            return Ok(JobOutcome::Waiting(
                "the same torrent is already running in another job".into(),
            ));
        }
        let _active = ActiveGuard {
            inner: Arc::clone(&self.inner),
            hash: info_hash.clone(),
        };
        let fail = |class, msg: String| self.fail(id, &record, None, JobError::new(class, msg));
        let Some(provider) = self.torrent_provider() else {
            return fail(
                ErrorClass::Permanent,
                "this build has no BitTorrent support".into(),
            );
        };
        let out_dir = match self.torrent_output_dir(&record) {
            Ok(d) => d,
            Err(e) => return self.fail(id, &record, None, e),
        };

        // ---- resolving: add to the session ----
        store.set_state(id, &JobState::Resolving)?;
        progress.send_modify(|p| p.phase = "resolving");
        let saved = store.get_torrent_state(id)?;
        let saved_metainfo = store.get_torrent_metainfo(id)?;
        let select = match (&saved, &record.request.source) {
            (Some(s), _) => Some(s.info.selected_indices()),
            (None, Source::Torrent { select, .. }) => select.clone(),
            _ => None,
        };
        // What the driver starts with: only the files that come first, if any do.
        let start_with = match (&saved, &record.request.source) {
            (Some(s), _) => Some(s.info.wanted_now(&s.file_done)),
            (None, Source::Torrent { first, .. }) if !first.is_empty() => Some(first.clone()),
            _ => select.clone(),
        };
        let (src, peers) = match torrent_source(&record.request.source, saved_metainfo) {
            Ok(x) => x,
            Err(m) => return fail(ErrorClass::Permanent, m),
        };
        let driver = tokio::select! {
            () = cancel.cancelled() => return self.pause(id),
            d = provider.driver() => match d {
                Ok(d) => d,
                Err(e) => return fail(ErrorClass::Local, format!("could not start BitTorrent: {e}")),
            },
        };
        let mut req = AddRequest {
            source: src,
            output_dir: out_dir.clone(),
            only_files: start_with,
            peers,
            metadata_timeout: METADATA_TIMEOUT,
            limits: job_limits(&record.request.policy),
        };
        // The metadata first: nothing is fetched or written before it has been judged.
        let md = tokio::select! {
            () = cancel.cancelled() => return self.pause(id),
            r = driver.inspect(&req) => match r {
                Ok(m) => m,
                Err(TorrentError::Invalid(m)) => return fail(ErrorClass::Permanent, m),
                Err(e) => return fail(ErrorClass::Transient, e.to_string()),
            },
        };
        if md.info.info_hash != info_hash {
            return fail(
                ErrorClass::Permanent,
                format!(
                    "the torrent has info-hash {}, not the requested {info_hash}",
                    md.info.info_hash
                ),
            );
        }
        let mut info = md.info.clone();
        if let Some(s) = &saved {
            // An earlier run's name stays, however names are cleaned now.
            info.name.clone_from(&s.info.name);
            // The user's selection (possibly changed while the job was stopped) wins.
            let _ = info.select(&s.info.selected_indices());
            for f in &mut info.files {
                f.first = s.info.files.iter().any(|o| o.index == f.index && o.first);
            }
        } else if let Source::Torrent { first, .. } = &record.request.source {
            let all = || info.files.iter().map(|f| f.index).collect();
            let mut files = select.unwrap_or_else(all);
            files.extend(first);
            if let Err(e) = info.select(&files).and_then(|()| info.set_first(first)) {
                return fail(ErrorClass::Permanent, e.to_string());
            }
        }
        if info.selected_indices().is_empty() {
            return fail(ErrorClass::Permanent, "no file is selected".into());
        }
        if let Some(e) = super::too_large(&record.request, info.selected_size()) {
            return self.fail(id, &record, None, e);
        }
        // The place recorded in an earlier run, else one where nothing is yet.
        let recorded = record
            .resolved
            .as_ref()
            .map(|r| r.part_path.clone())
            .filter(|p| !p.as_os_str().is_empty());
        let data_root = match recorded {
            Some(root) => root,
            None => {
                let single = md.data_root == out_dir;
                if let Err(e) = ndm_torrent::check_names(&md.info, single) {
                    return fail(ErrorClass::Permanent, e.to_string());
                }
                match reserve_place(&out_dir, &md.info.name, single) {
                    Ok(root) => root,
                    Err(e) => {
                        return fail(
                            ErrorClass::Local,
                            format!("cannot prepare {}: {e}", out_dir.display()),
                        );
                    }
                }
            }
        };
        // Who helped in an earlier run stays on record.
        let helped = record.resolved.as_ref().and_then(|r| r.together.clone());
        let resolved = Resolved {
            final_url: record.request.source.display(),
            size: Some(info.selected_size()),
            accepts_ranges: false,
            content_type: None,
            etag: None,
            last_modified: None,
            filename: info.name.clone(),
            part_path: data_root.clone(),
            restarts: 0,
            target: None,
            together: helped,
        };
        // On record before any data is written, so that every later run finds it.
        store.save_fresh_resolution(id, &resolved)?;
        store.put_torrent_state(
            id,
            &TorrentJobState {
                file_done: saved.map(|s| s.file_done).unwrap_or_default(),
                info: info.clone(),
            },
            Some(&md.metainfo),
        )?;
        req.source = TorrentSource::File(md.metainfo.clone());
        let md = tokio::select! {
            () = cancel.cancelled() => {
                let _ = driver.remove(&info_hash, false).await;
                return self.pause(id);
            }
            r = driver.add_at(&req, &data_root) => match r {
                Ok(m) => m,
                Err(TorrentError::Invalid(m)) => return fail(ErrorClass::Permanent, m),
                Err(e) => return fail(ErrorClass::Transient, e.to_string()),
            },
        };
        // The files the driver works on; fewer than the selected ones while some come first.
        let mut applied = md.info.selected_indices();
        store.set_state(id, &JobState::Transferring)?;

        // ---- transferring, then seeding (opt-in) ----
        // The selection can change while we run (the select endpoint writes the store).
        let selection = || -> Result<TorrentInfo, EngineError> {
            Ok(store
                .get_torrent_state(id)?
                .map_or_else(|| info.clone(), |s| s.info))
        };
        let mut last_ckpt = Instant::now();
        let policy = lock(&self.inner.torrent).policy;
        let mut seeding: Option<Instant> = None;
        let mut helpers =
            torrent_together::Helpers::new(self, id, &progress, &info_hash, &md.metainfo, &req);
        let (last, current) = loop {
            let mut st = match driver.status(&info_hash).await {
                Ok(s) => s,
                Err(e) => {
                    return fail(ErrorClass::Transient, format!("lost the torrent: {e}"));
                }
            };
            let current = selection()?;
            // The driver counts the files it works on; the job is all selected ones.
            (st.done, st.total) = (
                current.selected_done(&st.live.file_done),
                current.selected_size(),
            );
            let all_there = st.done >= st.total;
            let phase = if seeding.is_some() {
                "seeding"
            } else {
                phase_of(&st)
            };
            publish(&progress, &current, &st, phase, seeding.is_some());
            if last_ckpt.elapsed() >= CHECKPOINT {
                last_ckpt = Instant::now();
                store.set_torrent_progress(id, &st.live.file_done)?;
            }
            if st.phase == Phase::Error {
                let m = st.error.clone().unwrap_or_else(|| "torrent error".into());
                let _ = driver.remove(&info_hash, false).await;
                return fail(ErrorClass::Transient, m);
            }
            if st.phase != Phase::Checking {
                let want = current.wanted_now(&st.live.file_done);
                if want != applied {
                    // Files added while it runs count against the limit too.
                    if let Some(e) = super::too_large(&record.request, current.selected_size()) {
                        helpers.stop().await;
                        let _ = driver.remove(&info_hash, false).await;
                        return self.fail(id, &record, None, e);
                    }
                    match driver.select_files(&info_hash, &want).await {
                        Ok(()) => {
                            applied = want;
                            continue;
                        }
                        // Try again at the next poll.
                        Err(e) => tracing::warn!(error = %e, "could not change the files"),
                    }
                }
            }
            // Other devices help while something is missing, if the job asks for it.
            let missing = (!all_there && seeding.is_none()).then_some(&st);
            helpers.follow(&driver, &current, missing, &cancel).await;
            if all_there && st.phase == Phase::Finished {
                let since = *seeding.get_or_insert_with(Instant::now);
                let size = current.selected_size().max(1);
                if seed_limit_reached(&policy, st.live.uploaded, size, since.elapsed()) {
                    break (st, current);
                }
            } else {
                // Files were added while it was seeding: back to downloading.
                seeding = None;
            }
            tokio::select! {
                () = cancel.cancelled() => {
                    if seeding.is_some() {
                        // Stopping a seed is not stopping the job: what we have is complete.
                        break (st, current);
                    }
                    store.set_torrent_progress(id, &st.live.file_done)?;
                    helpers.stop().await;
                    let _ = driver.remove(&info_hash, false).await;
                    return self.pause(id);
                }
                () = tokio::time::sleep(if seeding.is_some() { POLL * 4 } else { POLL }) => {}
            }
        };
        helpers.stop().await;
        store.set_torrent_progress(id, &last.live.file_done)?;
        // NDM is not a seeding box: leave the swarm now.
        let _ = driver.remove(&info_hash, false).await;
        if cancel.is_cancelled() {
            return self.pause(id);
        }

        // ---- verifying: the selected files are there; hash them if wanted ----
        store.set_state(id, &JobState::Verifying)?;
        progress.send_modify(|p| {
            p.phase = "verifying";
            p.torrent = None;
        });
        let jobs: Vec<HashJob> = current
            .files
            .iter()
            .filter(|f| f.selected)
            .map(|f| HashJob {
                path: md.data_root.join(&f.path),
                file: f.clone(),
            })
            .collect();
        let stop = cancel.clone();
        let hash = self.wants_hash(&record.request);
        let hashed = tokio::task::spawn_blocking(move || hash_files(&jobs, &stop, hash))
            .await
            .map_err(|e| EngineError::Torrent(e.to_string()))?;
        let hashed = match hashed {
            Ok(h) => h,
            Err(HashStop::Cancelled) => return self.pause(id),
            Err(HashStop::Failed(m)) => return fail(ErrorClass::Local, m),
        };

        // ---- materialising: cache, receipt ----
        store.set_state(id, &JobState::Materialising)?;
        progress.send_modify(|p| p.phase = "materialising");
        let job = TorrentFinish {
            cas: self.inner.cas.clone(),
            record: record.clone(),
            info: current,
            data_root: md.data_root.clone(),
            cache_only: matches!(record.request.dest, Destination::CacheOnly),
            hashed,
            fetched: last.fetched,
            uploaded: last.live.uploaded,
            pause: self.inner.cfg.debug_materialise_delay,
        };
        let receipt = match tokio::task::spawn_blocking(move || finish_torrent(&job))
            .await
            .map_err(std::io::Error::other)
            .and_then(|r| r)
        {
            Ok(r) => r,
            Err(e) if is_disk_full(&e) => {
                return self.wait_for_space(id, &format!("while materialising: {e}"));
            }
            Err(e) => return fail(ErrorClass::Local, e.to_string()),
        };
        if matches!(record.request.dest, Destination::CacheOnly) {
            // The job's scratch folder, around the torrent's own.
            let _ = std::fs::remove_dir(&out_dir);
        }
        store.finish_job(&receipt)?;
        progress.send_modify(|p| {
            p.bytes_done = receipt.size;
            p.total = Some(receipt.size);
            p.phase = "done";
        });
        Ok(JobOutcome::Done(receipt))
    }
}

/// A place for a new torrent's files where nothing is yet, taken at once so that nothing
/// else gets it: the folder the file paths are relative to. A torrent of several files gets
/// a folder of its own. One file goes into `out_dir`, or into a folder of its own there
/// when the name is taken.
fn reserve_place(out_dir: &Path, name: &str, single: bool) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(out_dir)?;
    let mut folder = ndm_torrent::folder_name(name);
    if single {
        match File::create_new(out_dir.join(name)) {
            Ok(_) => return Ok(out_dir.to_path_buf()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        if let Some(stem) = Path::new(name).file_stem() {
            folder = ndm_torrent::folder_name(&stem.to_string_lossy());
        }
    }
    // Numbered like other names that are taken; a folder's dots are not an extension.
    for n in 0..10_000 {
        let path = out_dir.join(match n {
            0 => folder.clone(),
            n => format!("{folder} ({n})"),
        });
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

fn phase_of(st: &Status) -> &'static str {
    match st.phase {
        Phase::Checking => "checking",
        _ => "transferring",
    }
}

/// Has a finished torrent seeded enough? With no limit set it never seeds at
/// all, so the answer is yes at once.
fn seed_limit_reached(
    policy: &SeedPolicy,
    uploaded: u64,
    selected_bytes: u64,
    elapsed: Duration,
) -> bool {
    if !policy.seeds() {
        return true;
    }
    let ratio = policy
        .ratio_percent
        .is_some_and(|r| uploaded.saturating_mul(100) / selected_bytes.max(1) >= u64::from(r));
    let time = policy
        .minutes
        .is_some_and(|m| elapsed >= Duration::from_secs(u64::from(m) * 60));
    ratio || time
}

/// A torrent's own limits must be at least what the library can enforce.
fn check_torrent_limits(l: Limits) -> Result<(), EngineError> {
    for (name, v) in [("download", l.down_bps), ("upload", l.up_bps)] {
        if v.is_some_and(|v| v < ndm_torrent::MIN_LIMIT_BPS) {
            return Err(EngineError::Torrent(format!(
                "a torrent {name} limit must be at least {} bytes per second (16 KiB/s)",
                ndm_torrent::MIN_LIMIT_BPS
            )));
        }
    }
    Ok(())
}

/// The limits a torrent job starts with: the ones stored in its policy.
fn job_limits(policy: &ndm_types::Policy) -> Limits {
    let cap = |v: Option<u64>| v.map(|v| u32::try_from(v).unwrap_or(u32::MAX));
    Limits {
        down_bps: cap(policy.max_bytes_per_sec),
        up_bps: cap(policy.max_up_bytes_per_sec),
    }
}

/// What to give the driver for a torrent source: the saved `.torrent` bytes
/// first (no swarm needed), then the request's file, then the magnet link.
fn torrent_source(
    source: &Source,
    saved: Option<Vec<u8>>,
) -> Result<(TorrentSource, Vec<SocketAddr>), String> {
    let Source::Torrent {
        magnet,
        metainfo,
        peers,
        ..
    } = source
    else {
        return Err("not a torrent".into());
    };
    let mut addrs = Vec::new();
    for p in peers {
        addrs.push(
            SocketAddr::from_str(p).map_err(|_| format!("peer {p:?} is not an ip:port address"))?,
        );
    }
    let src = if let Some(bytes) = saved {
        TorrentSource::File(bytes)
    } else if let Some(b64) = metainfo {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("the .torrent data is not valid base64: {e}"))?;
        TorrentSource::File(bytes)
    } else if let Some(m) = magnet {
        TorrentSource::Magnet(m.clone())
    } else {
        return Err("the torrent has neither a magnet link nor a .torrent file".into());
    };
    Ok((src, addrs))
}

/// Fill the progress watch from a driver snapshot.
fn publish(
    tx: &watch::Sender<Progress>,
    info: &TorrentInfo,
    st: &Status,
    phase: &'static str,
    seeding: bool,
) {
    let mut offset = 0u64;
    let parts: Vec<crate::PartProgress> = info
        .files
        .iter()
        .filter(|f| f.selected)
        .map(|f| {
            let start = offset;
            offset += f.size;
            let done = st
                .live
                .file_done
                .get(f.index as usize)
                .copied()
                .unwrap_or(0)
                .min(f.size);
            crate::PartProgress {
                start,
                end: offset,
                done,
                active: done < f.size && st.live.peers > 0,
            }
        })
        .filter(|p| p.end > p.start)
        .collect();
    tx.send_modify(|p| {
        p.bytes_done = st.done;
        p.total = Some(st.total);
        p.filename.clone_from(&info.name);
        p.phase = phase;
        p.parts = parts;
        let mut live = st.live.clone();
        live.seeding = seeding;
        p.torrent = Some(live);
    });
}

/// Check that each selected file is there with its size and, with `hash`, compute its
/// SHA-256 and BLAKE3; in torrent order. (The pieces were checked while downloading.)
fn hash_files(
    jobs: &[HashJob],
    cancel: &CancellationToken,
    hash: bool,
) -> Result<Vec<(u32, Option<crate::hasher::Digests>)>, HashStop> {
    let mut out = Vec::with_capacity(jobs.len());
    let mut buf = vec![0u8; 1 << 20];
    for j in jobs {
        let io = |e: std::io::Error| HashStop::Failed(format!("{}: {e}", j.path.display()));
        let mut f = File::open(&j.path).map_err(io)?;
        let len = f.metadata().map_err(io)?.len();
        if len != j.file.size {
            return Err(HashStop::Failed(format!(
                "{} has {len} bytes, the torrent says {}",
                j.path.display(),
                j.file.size
            )));
        }
        if !hash {
            out.push((j.file.index, None));
            continue;
        }
        let mut h = DualHasher::new();
        loop {
            if cancel.is_cancelled() {
                return Err(HashStop::Cancelled);
            }
            let n = f.read(&mut buf).map_err(io)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        out.push((j.file.index, Some(h.finish())));
    }
    Ok(out)
}

struct TorrentFinish {
    cas: Option<Cas>,
    record: JobRecord,
    info: TorrentInfo,
    data_root: PathBuf,
    cache_only: bool,
    hashed: Vec<(u32, Option<crate::hasher::Digests>)>,
    fetched: u64,
    uploaded: u64,
    pause: Duration,
}

/// Put every file into the cache (where the cache mode says so) and build the receipt.
fn finish_torrent(j: &TorrentFinish) -> std::io::Result<Receipt> {
    let mut files = Vec::with_capacity(j.hashed.len());
    let mut size = 0u64;
    let found: Vec<PathBuf> = (j.info.files.iter())
        .filter(|f| j.hashed.iter().any(|(index, _)| *index == f.index))
        .map(|f| j.data_root.join(&f.path))
        .collect();
    crate::origin::mark(&found.iter().map(PathBuf::as_path).collect::<Vec<_>>());
    for (index, digests) in &j.hashed {
        let Some(f) = j.info.files.iter().find(|f| f.index == *index) else {
            continue;
        };
        let on_disk = j.data_root.join(&f.path);
        let disk_path = match j.cas.as_ref().zip(digests.as_ref()) {
            Some((cas, digests)) => {
                let key = ndm_types::source_key(&j.record.request.source);
                let row = SourceRecord {
                    source_key: format!("{key}:{index}"),
                    blob_digest: None,
                    etag: None,
                    last_modified: None,
                    size: Some(f.size),
                    final_url: Some(j.record.request.source.display()),
                    filename: Some(f.path.clone()),
                    updated_at_ms: 0,
                };
                cas.place(&Placement {
                    part: &on_disk,
                    target: (!j.cache_only).then_some(on_disk.as_path()),
                    digests,
                    size: f.size,
                    source: Some(row),
                    pause: j.pause,
                })?
            }
            None => on_disk,
        };
        size += f.size;
        files.push(ReceiptFile {
            index: *index,
            path: f.path.clone(),
            disk_path: disk_path.to_string_lossy().into_owned(),
            size: f.size,
            sha256: digests
                .as_ref()
                .map_or_else(String::new, |d| d.sha256.clone()),
            blake3: digests
                .as_ref()
                .map_or_else(String::new, |d| d.blake3.clone()),
        });
    }
    if j.cache_only {
        // The files are in the cache now; the scratch folder is empty.
        let _ = std::fs::remove_dir_all(&j.data_root);
    }
    let (sha256, blake3) = match files.as_slice() {
        [one] => (one.sha256.clone(), one.blake3.clone()),
        many if many.iter().any(|f| f.sha256.is_empty()) => (String::new(), String::new()),
        many => manifest_digests(many),
    };
    let path = match (j.info.is_single_file(), files.first()) {
        (_, Some(f)) if j.cache_only => PathBuf::from(&f.disk_path),
        (true, Some(f)) => PathBuf::from(&f.disk_path),
        _ => j.data_root.clone(),
    };
    Ok(Receipt {
        job_id: j.record.id,
        source_url: j.record.request.source.display(),
        final_url: j.record.request.source.display(),
        path,
        size,
        sha256,
        blake3,
        verified: None,
        etag: None,
        last_modified: None,
        started_at_ms: j.record.created_at_ms,
        finished_at_ms: ndm_store::now_ms(),
        bytes_downloaded: j.fetched,
        restarts: 0,
        from_cache: false,
        torrent: Some(TorrentReceipt {
            info_hash: j.info.info_hash.clone(),
            info_hash_v2: j.info.info_hash_v2.clone(),
            name: j.info.name.clone(),
            piece_length: j.info.piece_length,
            piece_count: j.info.piece_count,
            files,
            uploaded_bytes: j.uploaded,
        }),
        publisher: None,
    })
}

/// The digest of several files together: SHA-256 and BLAKE3 of the manifest
/// `index<TAB>path<TAB>sha256<TAB>blake3<LF>` (one line per file).
fn manifest_digests(files: &[ReceiptFile]) -> (String, String) {
    let mut h = DualHasher::new();
    for f in files {
        h.update(format!("{}\t{}\t{}\t{}\n", f.index, f.path, f.sha256, f.blake3).as_bytes());
    }
    let d = h.finish();
    (d.sha256, d.blake3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeding_limits() {
        let none = SeedPolicy::default();
        assert!(seed_limit_reached(&none, 0, 100, Duration::ZERO));
        let ratio = SeedPolicy {
            ratio_percent: Some(150),
            minutes: None,
        };
        assert!(!seed_limit_reached(
            &ratio,
            100,
            100,
            Duration::from_secs(3600)
        ));
        assert!(seed_limit_reached(&ratio, 150, 100, Duration::ZERO));
        let both = SeedPolicy {
            ratio_percent: Some(100),
            minutes: Some(2),
        };
        assert!(!seed_limit_reached(
            &both,
            10,
            100,
            Duration::from_secs(119)
        ));
        assert!(seed_limit_reached(&both, 10, 100, Duration::from_secs(120)));
        assert!(seed_limit_reached(&both, 100, 100, Duration::ZERO));
    }

    #[test]
    fn saved_metainfo_beats_the_request() {
        let src = Source::magnet("magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a")
            .expect("magnet");
        let (s, _) = torrent_source(&src, Some(b"saved".to_vec())).expect("source");
        assert_eq!(s, TorrentSource::File(b"saved".to_vec()));
        let (s, _) = torrent_source(&src, None).expect("source");
        assert!(matches!(s, TorrentSource::Magnet(_)));
    }

    #[test]
    fn peers_must_be_socket_addresses() {
        let mut src =
            Source::magnet("magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a")
                .expect("magnet");
        if let Source::Torrent { peers, .. } = &mut src {
            peers.push("127.0.0.1:6881".into());
        }
        assert_eq!(torrent_source(&src, None).expect("ok").1.len(), 1);
        if let Source::Torrent { peers, .. } = &mut src {
            peers.push("example.com:6881".into());
        }
        assert!(torrent_source(&src, None).is_err());
    }

    #[test]
    fn manifest_digest_depends_on_every_file() {
        let f = |i, p: &str, h: &str| ReceiptFile {
            index: i,
            path: p.into(),
            disk_path: String::new(),
            size: 1,
            sha256: h.into(),
            blake3: h.into(),
        };
        let a = manifest_digests(&[f(0, "a", "11"), f(1, "b", "22")]);
        let b = manifest_digests(&[f(0, "a", "11"), f(1, "b", "23")]);
        assert_ne!(a, b);
        assert_eq!(a, manifest_digests(&[f(0, "a", "11"), f(1, "b", "22")]));
    }
}
