//! [`TorrentDriver`] on librqbit. Nothing in here leaks a librqbit type.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use librqbit::api::TorrentIdOrHash;
use librqbit::dht::{DhtPersistenceConfig, Id20};
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, Api, DhtSessionConfig, ListenerMode,
    ListenerOptions, Session, SessionOptions, SessionPersistenceConfig, TorrentStatsState,
};
use ndm_types::torrent::{TorrentFile, TorrentInfo, TorrentLive};

use crate::resume::ResumeStore;
use crate::{
    AddRequest, FileReader, Limits, MIN_LIMIT_BPS, Metadata, Phase, Status, TorrentConfig,
    TorrentDriver, TorrentError, TorrentProvider, TorrentSource, Wanted, piece_map,
};

type ManagedTorrentHandle = Arc<librqbit::ManagedTorrent>;

fn other(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Other(format!("{e:#}"))
}

/// A [`TorrentProvider`] that starts the librqbit session on first use.
pub struct LazySession {
    cfg: std::sync::Mutex<TorrentConfig>,
    session: tokio::sync::OnceCell<Arc<TorrentSession>>,
}

impl LazySession {
    /// Nothing is started until the first torrent needs it.
    pub fn new(cfg: TorrentConfig) -> Self {
        Self {
            cfg: std::sync::Mutex::new(cfg),
            session: tokio::sync::OnceCell::new(),
        }
    }
}

#[async_trait]
impl TorrentProvider for LazySession {
    async fn driver(&self) -> Result<Arc<dyn TorrentDriver>, TorrentError> {
        let s = self
            .session
            .get_or_try_init(|| async {
                let cfg = self
                    .cfg
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                tracing::info!(listen = %cfg.listen, dht = cfg.dht, "starting the BitTorrent session");
                TorrentSession::new(cfg).await.map(Arc::new)
            })
            .await?;
        Ok(Arc::clone(s) as Arc<dyn TorrentDriver>)
    }

    fn current(&self) -> Option<Arc<dyn TorrentDriver>> {
        self.session
            .get()
            .map(|s| Arc::clone(s) as Arc<dyn TorrentDriver>)
    }

    fn set_limits(&self, limits: Limits) {
        self.cfg
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .limits = limits;
        if let Some(s) = self.session.get() {
            s.set_limits(limits);
        }
    }

    fn forget(&self, info_hash: &str) {
        if let Some(s) = self.session.get() {
            return s.forget(info_hash);
        }
        // The session has not been started: only the files are there.
        if parse_hash(info_hash).is_ok() {
            let cfg = self
                .cfg
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            crate::resume::forget_in(&cfg.state_dir.join("resume"), info_hash);
        }
    }

    async fn shutdown(&self) {
        if let Some(s) = self.session.get() {
            s.shutdown().await;
        }
    }
}

/// A torrent session: one librqbit [`Session`] with its listener, DHT and rate limits.
pub struct TorrentSession {
    session: Arc<Session>,
    api: Api,
    /// Torrents this driver added, by info-hash (hex).
    entries: std::sync::Mutex<HashMap<String, Entry>>,
    /// Saved piece bitfields for a fast resume (`None` = always check everything).
    resume: Option<ResumeStore>,
    /// Held for writing while a torrent is restarted to change its limits.
    gate: tokio::sync::RwLock<()>,
    fast_resumes: AtomicU64,
}

/// What the driver remembers about a torrent it added.
struct Entry {
    metainfo: Vec<u8>,
    data_root: PathBuf,
    /// Real files (no padding): path inside the torrent and size.
    files: Vec<(String, u64)>,
    peers: Vec<std::net::SocketAddr>,
    limits: Limits,
    /// Counters of earlier runs of this torrent in this session (a limit change restarts it).
    carry_fetched: u64,
    carry_uploaded: u64,
}

impl TorrentSession {
    /// Start a session on the current tokio runtime.
    pub async fn new(cfg: TorrentConfig) -> Result<Self, TorrentError> {
        std::fs::create_dir_all(&cfg.state_dir).map_err(other)?;
        let resume = if cfg.fast_resume {
            Some(ResumeStore::open(cfg.state_dir.join("resume")).map_err(other)?)
        } else {
            None
        };
        let resume_dir = resume.as_ref().map(|r| r.dir().to_path_buf());
        let opts = SessionOptions {
            dht: cfg.dht.then(|| DhtSessionConfig {
                bootstrap_addrs: None,
                port: None,
                persistence: Some(DhtPersistenceConfig {
                    dump_interval: None,
                    config_filename: Some(cfg.state_dir.join("dht.json")),
                }),
            }),
            disable_trackers: !cfg.trackers,
            // We keep our own records (the job database); librqbit must not
            // restart torrents by itself. Its persistence folder only holds the
            // piece bitfields of the fast resume (see `resume.rs`); the session
            // list is wiped at start and the bitfields without a matching
            // fingerprint of the files are dropped.
            persistence: resume_dir.as_ref().map(|d| SessionPersistenceConfig::Json {
                folder: Some(d.clone()),
            }),
            fastresume: resume_dir.is_some(),
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: cfg.listen,
                enable_upnp_port_forwarding: cfg.upnp,
                ipv4_only: cfg.listen.is_ipv4(),
                ..ListenerOptions::default()
            }),
            ipv4_only: cfg.listen.is_ipv4(),
            disable_local_service_discovery: !cfg.lsd,
            peer_limit: cfg.peer_limit,
            ratelimits: limits_config(cfg.limits),
            // librqbit's own number, 8, and one for each reader.
            runtime_worker_threads: Some(8 + cfg.readers),
            client_name_and_version: Some(format!("NDM {}", env!("CARGO_PKG_VERSION"))),
            ..SessionOptions::default()
        };
        let session = Session::new_with_opts(cfg.state_dir.join("downloads"), opts)
            .await
            .map_err(other)?;
        let api = Api::new(Arc::clone(&session), None);
        Ok(Self {
            session,
            api,
            entries: std::sync::Mutex::new(HashMap::new()),
            resume,
            gate: tokio::sync::RwLock::new(()),
            fast_resumes: AtomicU64::new(0),
        })
    }

    /// How many adds so far found a saved bitfield that matched the files on
    /// disk (librqbit then only spot-checks pieces instead of hashing everything).
    pub fn fast_resume_offers(&self) -> u64 {
        self.fast_resumes.load(Ordering::Relaxed)
    }

    /// The address peers can connect to (tests point a second session at it).
    pub fn listen_addr(&self) -> Option<std::net::SocketAddr> {
        self.session.listen_addr()
    }

    fn handle(&self, hash: &str) -> Result<ManagedTorrentHandle, TorrentError> {
        let id = parse_hash(hash)?;
        self.session
            .get(TorrentIdOrHash::Hash(id))
            .ok_or_else(|| TorrentError::Unknown(hash.to_string()))
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn add_inner(
        &self,
        req: &AddRequest,
        list_only: bool,
        root: Option<&Path>,
    ) -> Result<Metadata, TorrentError> {
        check_supported(&req.source)?;
        check_limits(req.limits)?;
        let add = match &req.source {
            TorrentSource::Magnet(uri) => AddTorrent::from_url(uri.clone()),
            TorrentSource::File(bytes) => AddTorrent::from_bytes(bytes.clone()),
        };
        let only: Option<Vec<usize>> = req
            .only_files
            .as_ref()
            .map(|f| f.iter().map(|i| *i as usize).collect());
        let peers = (!req.peers.is_empty()).then(|| req.peers.clone());
        // Pass 1: the metadata (from the file, or from the swarm for a magnet link).
        let first = AddTorrentOptions {
            list_only: true,
            initial_peers: peers.clone(),
            ..AddTorrentOptions::default()
        };
        let resp = tokio::time::timeout(
            req.metadata_timeout,
            self.session.add_torrent(add, Some(first)),
        )
        .await
        .map_err(|_| TorrentError::Timeout(req.metadata_timeout))?
        .map_err(|e| TorrentError::Invalid(format!("{e:#}")))?;
        let AddTorrentResponse::ListOnly(l) = resp else {
            return Err(TorrentError::Other("unexpected add response".into()));
        };
        let metainfo = l.torrent_bytes.to_vec();
        // The metadata is what decides, not the link that led to it: a torrent
        // that turns out to be v2 only (a magnet with both hashes can lie) stops here.
        let hashes = ndm_types::torrent::metainfo_hashes(&metainfo)
            .map_err(|e| TorrentError::Invalid(e.to_string()))?;
        let mut info = info_of(l.info_hash, &l.info, req.only_files.as_deref())?;
        info.info_hash_v2 = hashes.v2;
        // librqbit uses an explicit output folder as is; a multi-file torrent
        // gets its own folder named after it.
        let data_root = if let Some(root) = root {
            root.to_path_buf()
        } else if l.info.info().files.is_some() {
            req.output_dir.join(&info.name)
        } else {
            req.output_dir.clone()
        };
        let metadata = Metadata {
            info,
            metainfo,
            data_root: data_root.clone(),
        };
        if list_only {
            return Ok(metadata);
        }
        // Pass 2: start it, from the bytes pass 1 produced (no second swarm lookup).
        let entry = Entry {
            metainfo: metadata.metainfo.clone(),
            data_root,
            files: metadata
                .info
                .files
                .iter()
                .map(|f| (f.path.clone(), f.size))
                .collect(),
            peers: req.peers.clone(),
            limits: req.limits,
            carry_fetched: 0,
            carry_uploaded: 0,
        };
        let id = l.info_hash;
        if self.session.get(TorrentIdOrHash::Hash(id)).is_some() {
            // Already running: not an error, nothing to restart.
            self.entries().entry(id.as_string()).or_insert(entry);
            return Ok(metadata);
        }
        self.start(id, &entry, only).await?;
        self.entries().insert(id.as_string(), entry);
        Ok(metadata)
    }

    /// Add a torrent whose metadata we have to the session and let it run.
    async fn start(
        &self,
        id: Id20,
        e: &Entry,
        only: Option<Vec<usize>>,
    ) -> Result<(), TorrentError> {
        if let Some(r) = &self.resume
            && r.prepare(&id.as_string(), &e.data_root, &e.files)
        {
            self.fast_resumes.fetch_add(1, Ordering::Relaxed);
        }
        let opts = AddTorrentOptions {
            overwrite: true,
            only_files: only,
            output_folder: Some(e.data_root.to_string_lossy().into_owned()),
            initial_peers: (!e.peers.is_empty()).then(|| e.peers.clone()),
            ratelimits: limits_config(e.limits),
            ..AddTorrentOptions::default()
        };
        self.session
            .add_torrent(AddTorrent::from_bytes(e.metainfo.clone()), Some(opts))
            .await
            .map_err(other)?;
        Ok(())
    }

    /// Take a torrent out of the session. Unless its data is deleted, its piece
    /// bitfield and a fingerprint of the files are saved first: the next add
    /// then needs no full check.
    async fn leave(&self, id: Id20, delete_data: bool) -> Result<(), TorrentError> {
        if self.session.get(TorrentIdOrHash::Hash(id)).is_none() {
            return Ok(());
        }
        let haves = (!delete_data && self.resume.is_some())
            .then(|| self.api.api_dump_haves(TorrentIdOrHash::Hash(id)).ok())
            .flatten();
        self.session
            .delete(TorrentIdOrHash::Hash(id), delete_data)
            .await
            .map_err(other)?;
        let key = id.as_string();
        if let Some(r) = &self.resume {
            if delete_data {
                r.forget(&key);
            } else if let Some((bits, _)) = haves {
                let saved = self
                    .entries()
                    .get(&key)
                    .map(|e| (e.data_root.clone(), e.files.clone()));
                if let Some((root, files)) = saved {
                    r.save(&key, bits.as_raw_slice(), &root, &files);
                }
            }
        }
        Ok(())
    }
}

fn limits_config(l: Limits) -> librqbit::limits::LimitsConfig {
    librqbit::limits::LimitsConfig {
        upload_bps: l.up_bps.and_then(NonZeroU32::new),
        download_bps: l.down_bps.and_then(NonZeroU32::new),
    }
}

fn parse_hash(hash: &str) -> Result<Id20, TorrentError> {
    Id20::from_str(hash).map_err(|e| TorrentError::Invalid(format!("info-hash {hash:?}: {e}")))
}

/// A v2-only torrent is refused up front, in words (the library would fail with a raw parse error or hang).
fn check_supported(source: &TorrentSource) -> Result<(), TorrentError> {
    let res = match source {
        TorrentSource::File(bytes) => ndm_types::torrent::metainfo_hashes(bytes).map(|_| ()),
        TorrentSource::Magnet(uri) => ndm_types::torrent::Magnet::parse(uri).map(|_| ()),
    };
    match res {
        Err(e @ ndm_types::TypesError::Unsupported(_)) => Err(TorrentError::Invalid(e.to_string())),
        _ => Ok(()),
    }
}

/// librqbit's limiter hands out 16 KiB blocks: a smaller bucket would make it fail instead of slow down.
fn check_limits(l: Limits) -> Result<(), TorrentError> {
    for (name, v) in [("download", l.down_bps), ("upload", l.up_bps)] {
        if v.is_some_and(|v| v < MIN_LIMIT_BPS) {
            return Err(TorrentError::Invalid(format!(
                "a torrent {name} limit must be at least {MIN_LIMIT_BPS} bytes per second (16 KiB/s)"
            )));
        }
    }
    Ok(())
}

fn info_of(
    hash: Id20,
    v: &librqbit::ValidatedTorrentMetaV1Info<librqbit::ByteBufOwned>,
    selected: Option<&[u32]>,
) -> Result<TorrentInfo, TorrentError> {
    let mut files = Vec::new();
    for (i, f) in v.iter_file_details().enumerate() {
        // BEP 47 padding files (hybrid v1+v2 torrents have many) are never on
        // disk and not the user's business; their indices stay unused.
        if f.attrs().padding {
            continue;
        }
        let index = u32::try_from(i).unwrap_or(u32::MAX);
        let parts = f.filename.to_vec();
        if !safe_components(&parts) {
            return Err(TorrentError::Invalid(format!(
                "unsafe file path in torrent: {:?}",
                parts.join("/")
            )));
        }
        files.push(TorrentFile {
            index,
            path: parts.join("/"),
            size: f.len,
            selected: selected.is_none_or(|s| s.contains(&index)),
            first: false,
        });
    }
    let lengths = v.lengths();
    Ok(TorrentInfo {
        info_hash: hash.as_string(),
        info_hash_v2: None,
        name: safe_name(v.name().as_deref(), &hash.as_string()),
        piece_length: lengths.default_piece_length(),
        piece_count: lengths.total_pieces(),
        total_size: files.iter().map(|f| f.size).sum(),
        private: v.info().private,
        files,
    })
}

/// A path inside a torrent is only acceptable when every component is a plain
/// name: no `..`, no `.`, no separators, no drive letters, nothing empty. The
/// torrent comes from the network; it must not write outside its folder.
fn safe_components(parts: &[String]) -> bool {
    !parts.is_empty()
        && parts
            .iter()
            .all(|p| !p.is_empty() && p != "." && p != ".." && !p.contains(['/', '\\', '\0', ':']))
}

/// The torrent name as a single safe folder name.
fn safe_name(name: Option<&str>, fallback: &str) -> String {
    let cleaned: String = name
        .unwrap_or("")
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | '\0' | ':') || c.is_control() || crate::reorders_text(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned.to_string()
    }
}

#[async_trait]
impl TorrentDriver for TorrentSession {
    async fn inspect(&self, req: &AddRequest) -> Result<Metadata, TorrentError> {
        self.add_inner(req, true, None).await
    }

    async fn add(&self, req: &AddRequest) -> Result<Metadata, TorrentError> {
        self.add_inner(req, false, None).await
    }

    async fn add_at(&self, req: &AddRequest, root: &Path) -> Result<Metadata, TorrentError> {
        self.add_inner(req, false, Some(root)).await
    }

    fn forget(&self, hash: &str) {
        let running =
            parse_hash(hash).is_ok_and(|id| self.session.get(TorrentIdOrHash::Hash(id)).is_some());
        if !running && let Some(r) = &self.resume {
            r.forget(hash);
        }
    }

    async fn status(&self, hash: &str) -> Result<Status, TorrentError> {
        let _restart = self.gate.read().await;
        let h = self.handle(hash)?;
        let s = h.stats();
        let id = parse_hash(hash)?;
        // librqbit's own byte counts are per piece (files share pieces); we
        // count the selected files' bytes instead.
        let (done, total) = selected_bytes(&h, &s.file_progress);
        // `finished` alone is not trusted: a live torrent whose chunk tracker
        // is not readable reports it as true. Finished = librqbit says so *and*
        // every selected byte is verified.
        let complete = s.finished && total > 0 && done >= total;
        let phase = match s.state {
            TorrentStatsState::Initializing { .. } => Phase::Checking,
            TorrentStatsState::Error => Phase::Error,
            TorrentStatsState::Paused if complete => Phase::Finished,
            TorrentStatsState::Paused => Phase::Paused,
            TorrentStatsState::Live if complete => Phase::Finished,
            TorrentStatsState::Live => Phase::Downloading,
        };
        let (carry_fetched, carry_uploaded) = self
            .entries()
            .get(&id.as_string())
            .map_or((0, 0), |e| (e.carry_fetched, e.carry_uploaded));
        let (peers, seeds, down, up, fetched) = s.live.as_ref().map_or((0, 0, 0, 0, 0), |l| {
            (
                l.snapshot.peer_stats.live,
                l.snapshot.peer_stats.live_seeders,
                l.download_speed.as_bytes(),
                l.upload_speed.as_bytes(),
                l.snapshot.fetched_bytes + carry_fetched,
            )
        });
        let map = match self.api.api_dump_haves(TorrentIdOrHash::Hash(id)) {
            Ok((bits, n)) => piece_map(n, |p| bits.get(p as usize).is_some_and(|b| *b)),
            Err(_) => Vec::new(),
        };
        let live = TorrentLive {
            peers,
            seeds,
            down_bps: down,
            up_bps: up,
            uploaded: s.uploaded_bytes + carry_uploaded,
            file_done: s.file_progress.clone(),
            piece_map: map,
            seeding: false,
        };
        Ok(Status {
            phase,
            done,
            total,
            fetched,
            live,
            error: s.error,
        })
    }

    async fn select_files(&self, hash: &str, files: &[u32]) -> Result<(), TorrentError> {
        let h = self.handle(hash)?;
        let set: HashSet<usize> = files.iter().map(|i| *i as usize).collect();
        self.session
            .update_only_files(&h, &set)
            .await
            .map_err(other)
    }

    async fn read_file(&self, hash: &str, file: u32) -> Result<Box<dyn FileReader>, TorrentError> {
        let s = self.handle(hash)?.stream(file as usize);
        Ok(Box::new(s.await.map_err(other)?))
    }

    async fn pause(&self, hash: &str) -> Result<(), TorrentError> {
        let h = self.handle(hash)?;
        if h.is_paused() {
            return Ok(());
        }
        self.session.pause(&h).await.map_err(other)
    }

    async fn resume(&self, hash: &str) -> Result<(), TorrentError> {
        let h = self.handle(hash)?;
        if !h.is_paused() {
            return Ok(());
        }
        self.session.unpause(&h).await.map_err(other)
    }

    async fn remove(&self, hash: &str, delete_data: bool) -> Result<(), TorrentError> {
        let _restart = self.gate.read().await;
        let id = parse_hash(hash)?;
        let res = self.leave(id, delete_data).await;
        self.entries().remove(&id.as_string());
        res
    }

    async fn set_torrent_limits(&self, hash: &str, limits: Limits) -> Result<(), TorrentError> {
        check_limits(limits)?;
        let id = parse_hash(hash)?;
        let key = id.as_string();
        let _restart = self.gate.write().await;
        let live = self.session.get(TorrentIdOrHash::Hash(id)).is_some();
        let changed = {
            let mut entries = self.entries();
            let e = entries
                .get_mut(&key)
                .ok_or_else(|| TorrentError::Unknown(hash.to_string()))?;
            let changed = e.limits != limits;
            e.limits = limits;
            changed
        };
        if !changed || !live {
            return Ok(());
        }
        // librqbit fixes a torrent's limits when it is added: leave (the pieces
        // we have are saved) and come back at once, which is cheap with a fast resume.
        let h = self.handle(hash)?;
        let only = h.only_files();
        let s = h.stats();
        let fetched = s.live.as_ref().map_or(0, |l| l.snapshot.fetched_bytes);
        let uploaded = s.uploaded_bytes;
        let paused = h.is_paused();
        drop(h);
        self.leave(id, false).await?;
        let entry = {
            let mut entries = self.entries();
            let e = entries
                .get_mut(&key)
                .ok_or_else(|| TorrentError::Unknown(hash.to_string()))?;
            e.carry_fetched += fetched;
            e.carry_uploaded += uploaded;
            Entry {
                metainfo: e.metainfo.clone(),
                data_root: e.data_root.clone(),
                files: e.files.clone(),
                peers: e.peers.clone(),
                limits: e.limits,
                carry_fetched: 0,
                carry_uploaded: 0,
            }
        };
        self.start(id, &entry, only).await?;
        if paused && let Ok(h) = self.handle(hash) {
            let _ = self.session.pause(&h).await;
        }
        Ok(())
    }

    fn peers(&self, hash: &str) -> Vec<std::net::SocketAddr> {
        let Ok(id) = parse_hash(hash) else {
            return Vec::new();
        };
        // By default only those it is connected to.
        let id = TorrentIdOrHash::Hash(id);
        let stats = self.api.api_peer_stats(id, Default::default());
        let stats = stats.map(|s| s.peers).unwrap_or_default();
        stats.keys().filter_map(|a| a.parse().ok()).collect()
    }

    async fn wanted(&self, hash: &str) -> Result<Wanted, TorrentError> {
        let _restart = self.gate.read().await;
        let h = self.handle(hash)?;
        let only: Option<HashSet<usize>> = h.only_files().map(|v| v.into_iter().collect());
        let id = TorrentIdOrHash::Hash(parse_hash(hash)?);
        let (haves, _) = self.api.api_dump_haves(id).map_err(other)?;
        let md = h.metadata.load_full();
        let md = md.ok_or_else(|| TorrentError::Other("no metadata yet".into()))?;
        let piece = u64::from(md.info.lengths().default_piece_length()).max(1);
        let mut wanted = Wanted::default();
        let mut at = 0;
        for (i, f) in md.file_infos.iter().enumerate() {
            if f.attrs.padding || only.as_ref().is_some_and(|s| !s.contains(&i)) {
                continue;
            }
            wanted
                .files
                .push((u32::try_from(i).unwrap_or(u32::MAX), f.len));
            let (start, end) = (f.offset_in_torrent, f.offset_in_torrent + f.len);
            let mut from = start;
            while from < end {
                let p = from / piece;
                let to = ((p + 1) * piece).min(end);
                let there = usize::try_from(p)
                    .ok()
                    .and_then(|p| haves.get(p))
                    .is_some_and(|b| *b);
                if !there {
                    let gap = at + (from - start)..at + (to - start);
                    match wanted.missing.last_mut() {
                        Some(l) if l.end == gap.start => l.end = gap.end,
                        _ => wanted.missing.push(gap),
                    }
                }
                from = to;
            }
            at += f.len;
        }
        Ok(wanted)
    }

    fn listen_addr(&self) -> Option<std::net::SocketAddr> {
        Self::listen_addr(self)
    }

    fn set_limits(&self, limits: Limits) {
        self.session
            .ratelimits
            .set_download_bps(limits.down_bps.and_then(NonZeroU32::new));
        self.session
            .ratelimits
            .set_upload_bps(limits.up_bps.and_then(NonZeroU32::new));
    }

    async fn shutdown(&self) {
        // Leave properly so the next run can resume fast.
        let keys: Vec<String> = self.entries().keys().cloned().collect();
        for k in keys {
            if let Ok(id) = parse_hash(&k) {
                let _ = self.leave(id, false).await;
            }
        }
        self.session.stop().await;
    }
}

/// `(verified bytes, total bytes)` of the selected files.
fn selected_bytes(h: &ManagedTorrentHandle, file_progress: &[u64]) -> (u64, u64) {
    let Some(md) = h.metadata.load_full() else {
        return (0, 0);
    };
    let sel: Option<HashSet<usize>> = h.only_files().map(|v| v.into_iter().collect());
    md.file_infos
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.attrs.padding)
        .filter(|(i, _)| sel.as_ref().is_none_or(|s| s.contains(i)))
        .fold((0, 0), |(done, total), (i, f)| {
            let d = file_progress.get(i).copied().unwrap_or(0).min(f.len);
            (done + d, total + f.len)
        })
}

/// Create a `.torrent` file for the file or folder at `path` (used by tests
/// and by anything that wants to seed locally). Returns the file's bytes and
/// the info-hash.
pub async fn create_torrent_file(
    path: &Path,
    piece_length: Option<u32>,
) -> Result<(Vec<u8>, String), TorrentError> {
    let spawner = librqbit::spawn_utils::BlockingSpawner::new(1);
    let t = librqbit::create_torrent(
        path,
        librqbit::CreateTorrentOptions {
            name: None,
            trackers: Vec::new(),
            piece_length,
        },
        &spawner,
    )
    .await
    .map_err(other)?;
    let bytes = t.as_bytes().map_err(other)?;
    Ok((bytes.to_vec(), t.info_hash().as_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(p: &[&str]) -> Vec<String> {
        p.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn hostile_paths_are_rejected() {
        assert!(safe_components(&v(&["a", "b.txt"])));
        assert!(!safe_components(&v(&["..", "etc", "passwd"])));
        assert!(!safe_components(&v(&["a", ".."])));
        assert!(!safe_components(&v(&["/etc"])));
        assert!(!safe_components(&v(&["a\\b"])));
        assert!(!safe_components(&v(&["C:"])));
        assert!(!safe_components(&v(&[""])));
        assert!(!safe_components(&[]));
    }

    #[test]
    fn names_become_one_plain_folder() {
        assert_eq!(safe_name(Some("My Pack"), "h"), "My Pack");
        assert_eq!(safe_name(Some("../../etc"), "h"), "_.._etc");
        assert_eq!(safe_name(Some("/abs/path"), "h"), "_abs_path");
        assert_eq!(safe_name(Some(".."), "h"), "h");
        assert_eq!(safe_name(None, "h"), "h");
    }
}
