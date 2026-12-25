//! "Copy to this device": the finished file of a download on another device, as an entry of
//! the list like any download. The bytes come through [`ndm_mesh::Mesh::fetch`], which goes on
//! where it was; what is wanted is stored here, so a copy survives the end of the process.
//! Afterwards the file is published like every other one (`publish.rs`).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ndm_mesh::{DeviceId, Mesh};
use ndm_proto::{FetchState, FetchView};
use ndm_store::{Store, now_ms};
use ndm_types::{JobId, Receipt};
use ndm_view::{Change, FailClass, JobInput, PartInput, ReceiptInput, StateInput};
use serde::{Deserialize, Serialize};

use crate::app::{Core, lock};
use crate::records::{ActResult, Action};

const KEY: &str = "android.copies";
/// How often a running copy is looked at.
const LOOK: Duration = Duration::from_millis(400);
/// How often a device that does not answer is tried again.
const AGAIN: Duration = Duration::from_secs(30);

/// How far a copy is, as it is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CopyState {
    /// To be fetched, or being fetched.
    Wanted,
    Paused,
    Cancelled,
    Failed(String),
    /// All of it is here, with the checksum the other device gave.
    Here {
        path: PathBuf,
        blake3: String,
        at_ms: i64,
    },
}

/// One copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CopyJob {
    /// Its own id, in the same space as those of downloads.
    pub id: JobId,
    pub device: String,
    pub device_name: String,
    /// The download over there.
    pub job: JobId,
    pub name: String,
    pub size: Option<u64>,
    pub bytes_done: u64,
    pub state: CopyState,
    pub created_ms: i64,
    pub updated_ms: i64,
    #[serde(skip)]
    live: Live,
}

/// The part that ends with the process.
#[derive(Debug, Clone, Default)]
struct Live {
    /// The mesh's id of the copy under way.
    fetch: Option<String>,
    transferring: bool,
    /// The other device did not answer; tried again at this time.
    offline_until: Option<Instant>,
    speed: f64,
    seen: Option<(Instant, u64)>,
}

impl PartialEq for Live {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for Live {}

impl CopyJob {
    fn is_ended(&self) -> bool {
        matches!(
            self.state,
            CopyState::Here { .. } | CopyState::Failed(_) | CopyState::Cancelled
        )
    }

    /// The receipt a download would have, for publishing.
    pub fn receipt(&self) -> Option<Receipt> {
        let CopyState::Here {
            path,
            blake3,
            at_ms,
        } = &self.state
        else {
            return None;
        };
        Some(Receipt {
            job_id: self.id,
            source_url: String::new(),
            final_url: String::new(),
            path: path.clone(),
            size: self.size.unwrap_or(self.bytes_done),
            sha256: String::new(),
            blake3: blake3.clone(),
            verified: Some(true),
            etag: None,
            last_modified: None,
            started_at_ms: self.created_ms,
            finished_at_ms: *at_ms,
            bytes_downloaded: self.bytes_done,
            restarts: 0,
            from_cache: false,
            torrent: None,
            publisher: None,
        })
    }

    /// As the list model takes it; [`Core`] then adds where the file went.
    fn input(&self) -> JobInput {
        let state = match &self.state {
            CopyState::Wanted if self.live.offline_until.is_some() => {
                StateInput::Waiting(crate::text_with(
                    "copy-offline",
                    [("name".to_owned(), self.device_name.clone())].into(),
                ))
            }
            CopyState::Wanted if self.live.transferring => StateInput::Transferring,
            CopyState::Wanted => StateInput::Resolving,
            CopyState::Paused => StateInput::Paused,
            CopyState::Cancelled => StateInput::Cancelled,
            // The words are this file's own: see `copy_error`.
            CopyState::Failed(e) => StateInput::Failed {
                class: FailClass::Transient,
                message: e.clone(),
            },
            CopyState::Here { .. } => StateInput::Done,
        };
        // The "host" of the row is the device.
        let device = self.device_name.replace(['/', '?', '#', '@', ':'], " ");
        JobInput {
            key: self.id.to_string(),
            speed_bps: if state == StateInput::Transferring {
                self.live.speed as u64
            } else {
                0
            },
            state,
            url: format!("device://{device}"),
            dest_dir: String::new(),
            filename: self.name.clone(),
            size: self.size,
            bytes_done: self.bytes_done,
            // One part, and it comes from another device: drawn in that colour.
            parts: self
                .size
                .iter()
                .map(|&end| PartInput {
                    start: 0,
                    end,
                    done: self.bytes_done,
                    active: true,
                    peer: true,
                })
                .collect(),
            expect: None,
            receipt: self.receipt().map(|r| ReceiptInput {
                path: String::new(),
                files: Vec::new(),
                size: r.size,
                sha256: String::new(),
                blake3: r.blake3,
                verified: Some(true),
                from_cache: false,
                finished_at_ms: r.finished_at_ms,
                publisher: None,
            }),
            created_at_ms: self.created_ms,
            updated_at_ms: self.updated_ms,
            torrent: None,
            play_early: false,
            helpers: None,
            no_parts: false,
            in_pieces: false,
            together: None,
        }
    }

    /// Take over what the mesh says. True when something to store changed.
    fn follow(&mut self, v: &FetchView, online: bool) -> bool {
        let before = self.state.clone();
        if !v.name.is_empty() {
            self.name.clone_from(&v.name);
        }
        if v.size.is_some() {
            self.size = v.size;
            // Before the first byte the view says 0, although a part is there.
            self.bytes_done = v.bytes_done;
        }
        let now = Instant::now();
        match self.live.seen {
            Some((at, had)) if had <= v.bytes_done && v.state == FetchState::Transferring => {
                let dt = now.duration_since(at).as_secs_f64();
                let inst = (v.bytes_done - had) as f64 / dt.max(0.001);
                self.live.speed = if self.live.speed == 0.0 {
                    inst
                } else {
                    self.live.speed * 0.7 + inst * 0.3
                };
                self.live.seen = Some((now, v.bytes_done));
            }
            _ => {
                self.live.speed = 0.0;
                self.live.seen =
                    (v.state == FetchState::Transferring).then_some((now, v.bytes_done));
            }
        }
        self.live.transferring = v.state == FetchState::Transferring;
        match v.state {
            FetchState::Connecting | FetchState::Transferring => {}
            FetchState::Done => {
                self.live.fetch = None;
                self.state = CopyState::Here {
                    path: v.path.clone().unwrap_or_default().into(),
                    blake3: v.blake3.clone().unwrap_or_default(),
                    at_ms: now_ms(),
                };
            }
            FetchState::Stopped => self.live.fetch = None,
            FetchState::Failed if !online => {
                self.live.fetch = None;
                self.live.offline_until = Some(now + AGAIN);
            }
            FetchState::Failed => {
                self.live.fetch = None;
                self.state =
                    CopyState::Failed(crate::devices::words(v.error.as_deref().unwrap_or("")));
            }
        }
        if self.state != before {
            self.updated_ms = now_ms();
        }
        self.state != before
    }
}

pub(crate) fn load(store: &Store, paused: bool) -> Vec<CopyJob> {
    let mut all: Vec<CopyJob> = store
        .get_setting(KEY)
        .ok()
        .flatten()
        .and_then(|t| {
            serde_json::from_str(&t)
                .inspect_err(|e| tracing::error!("the list of copies is unreadable: {e}"))
                .ok()
        })
        .unwrap_or_default();
    if paused {
        for c in &mut all {
            if c.state == CopyState::Wanted {
                c.state = CopyState::Paused;
            }
        }
    }
    all
}

/// Carries out the wanted copies, for as long as the core lives.
pub(crate) async fn worker(core: std::sync::Weak<Core>, wake: std::sync::Arc<tokio::sync::Notify>) {
    loop {
        let Some(c) = core.upgrade() else { return };
        let busy = c.look_at_copies();
        drop(c);
        let _ = tokio::time::timeout(if busy { LOOK } else { AGAIN }, async {
            wake.notified().await;
            if busy {
                // Being woken is no reason to look more often.
                tokio::time::sleep(LOOK).await;
            }
        })
        .await;
    }
}

impl Core {
    fn copy_dir(&self, id: JobId) -> PathBuf {
        self.root().join(".copies").join(id.to_string())
    }

    pub(crate) fn copy(&self, id: JobId) -> Option<CopyJob> {
        lock(&self.copies).iter().find(|c| c.id == id).cloned()
    }

    /// The folder a finished file is in and what is known about it: of a download or a copy.
    pub(crate) fn finished(&self, id: JobId) -> Option<(PathBuf, Receipt)> {
        match self.copy(id) {
            Some(c) => Some((self.copy_dir(id), c.receipt()?)),
            None => Some((
                self.root().to_path_buf(),
                self.store.get_receipt(id).ok().flatten()?,
            )),
        }
    }

    fn save_copies(&self, all: &[CopyJob]) {
        let r = serde_json::to_string(all)
            .map_err(|e| e.to_string())
            .and_then(|t| self.store.set_setting(KEY, &t).map_err(|e| e.to_string()));
        if let Err(e) = r {
            tracing::error!("could not store the list of copies: {e}");
        }
    }

    /// Every copy as input for the list.
    pub(crate) fn copy_inputs(&self) -> Vec<JobInput> {
        let all = lock(&self.copies).clone();
        all.iter().filter_map(|c| self.copy_input(c)).collect()
    }

    fn copy_input(&self, c: &CopyJob) -> Option<JobInput> {
        let mut i = c.input();
        self.dress(c.id, &mut i).then_some(i)
    }

    pub(crate) fn put_copy(&self, c: &CopyJob) {
        match self.copy_input(c) {
            Some(i) => self.push(Change::Changed(Box::new(i))),
            None => self.push(Change::Removed(c.id.to_string())),
        }
    }

    /// Why a copy failed, as a sentence.
    pub(crate) fn copy_error(&self, key: &str) -> Option<String> {
        let all = lock(&self.copies);
        let c = all.iter().find(|c| c.id.to_string() == key)?;
        let CopyState::Failed(reason) = &c.state else {
            return None;
        };
        Some(crate::text_with(
            "copy-failed",
            [
                ("device".to_owned(), c.device_name.clone()),
                ("reason".to_owned(), reason.clone()),
            ]
            .into(),
        ))
    }

    /// Start what is wanted, follow what runs. True while something runs.
    fn look_at_copies(&self) -> bool {
        let resting = self.is_stopped();
        let mesh = self.mesh();
        let mut changed = Vec::new();
        let mut busy = false;
        {
            let mut all = lock(&self.copies);
            let mut store = false;
            for c in all.iter_mut().filter(|c| c.state == CopyState::Wanted) {
                let Some(mesh) = mesh.as_ref().filter(|_| !resting) else {
                    if c.live.fetch.take().is_some() || c.live.transferring {
                        c.live = Live::default();
                        changed.push(c.clone());
                    }
                    continue;
                };
                let online = c
                    .device
                    .parse::<DeviceId>()
                    .is_ok_and(|d| mesh.is_connected(d));
                if let Some(v) = c.live.fetch.as_ref().and_then(|f| mesh.fetch_state(f)) {
                    let was = (c.live.transferring, c.bytes_done);
                    store |= c.follow(&v, online);
                    if was != (c.live.transferring, c.bytes_done) || c.live.fetch.is_none() {
                        changed.push(c.clone());
                    }
                } else if online || c.live.offline_until.is_none_or(|t| t <= Instant::now()) {
                    let first = c.live.offline_until.is_none();
                    match self.begin(mesh, c) {
                        Ok(id) => {
                            c.live = Live {
                                fetch: Some(id),
                                // Still "waiting" until it answers, if it did not before.
                                offline_until: c.live.offline_until.filter(|_| !online),
                                ..Live::default()
                            };
                        }
                        Err(e) => {
                            c.state = CopyState::Failed(e);
                            store = true;
                        }
                    }
                    if first || online {
                        changed.push(c.clone());
                    }
                }
                if c.live.transferring {
                    c.live.offline_until = None;
                }
                busy |= c.live.fetch.is_some();
            }
            if store {
                self.save_copies(&all);
            }
        }
        for c in changed {
            self.put_copy(&c);
        }
        busy
    }

    fn begin(&self, mesh: &Mesh, c: &CopyJob) -> Result<String, String> {
        let device: DeviceId = c.device.parse().map_err(|e| format!("{e}"))?;
        mesh.fetch(device, c.job, &self.copy_dir(c.id))
            .map(|v| v.id)
            .map_err(|e| crate::devices::mesh_words(&e))
    }

    /// Change one copy, store it, show it and let the worker look.
    fn change_copy(&self, id: JobId, f: impl FnOnce(&mut CopyJob)) {
        let changed = {
            let mut all = lock(&self.copies);
            let Some(c) = all.iter_mut().find(|c| c.id == id) else {
                return;
            };
            f(c);
            c.updated_ms = now_ms();
            let c = c.clone();
            self.save_copies(&all);
            c
        };
        self.put_copy(&changed);
        self.copy_wake.notify_one();
    }

    fn halt(&self, id: JobId, state: CopyState) {
        if let (Some(mesh), Some(f)) = (self.mesh(), self.copy(id).and_then(|c| c.live.fetch)) {
            mesh.stop_fetch(&f);
        }
        self.change_copy(id, |c| {
            if !matches!(c.state, CopyState::Here { .. }) {
                c.state = state;
                c.live = Live::default();
            }
        });
    }

    /// Ask for a copy; one that is there already is continued.
    pub(crate) async fn add_copy(
        &self,
        device: String,
        device_name: String,
        job: JobId,
        name: String,
        size: Option<u64>,
    ) {
        self.run_again().await;
        let same = lock(&self.copies)
            .iter()
            .find(|c| {
                c.device == device && c.job == job && !matches!(c.state, CopyState::Here { .. })
            })
            .map(|c| c.id);
        if let Some(id) = same {
            self.change_copy(id, |c| c.state = CopyState::Wanted);
            return;
        }
        let c = CopyJob {
            id: JobId::new(),
            device,
            device_name,
            job,
            name,
            size,
            bytes_done: 0,
            state: CopyState::Wanted,
            created_ms: now_ms(),
            updated_ms: now_ms(),
            live: Live::default(),
        };
        let target = self.default_target();
        self.change_extra(c.id, |x| x.target = target);
        {
            let mut all = lock(&self.copies);
            all.push(c.clone());
            self.save_copies(&all);
        }
        self.put_copy(&c);
        self.copy_wake.notify_one();
    }

    /// Whether a copy of that download is under way (`false`) or here (`true`).
    pub(crate) fn copy_of(&self, device: &str, job: &str) -> Option<bool> {
        lock(&self.copies)
            .iter()
            .filter(|c| c.device == device && c.job.to_string() == job)
            .filter(|c| !matches!(c.state, CopyState::Failed(_) | CopyState::Cancelled))
            .map(|c| matches!(c.state, CopyState::Here { .. }))
            .next_back()
    }

    /// Copies that need the mesh now.
    pub(crate) fn wants_mesh(&self) -> bool {
        lock(&self.copies)
            .iter()
            .any(|c| c.state == CopyState::Wanted)
    }

    /// Pause, resume and cancel for a copy.
    pub(crate) async fn act_on_copy(&self, id: JobId, action: Action) -> ActResult {
        match action {
            Action::Pause => self.halt(id, CopyState::Paused),
            Action::Cancel => self.halt(id, CopyState::Cancelled),
            Action::Resume | Action::StartNow | Action::TryAgain => {
                self.run_again().await;
                self.change_copy(id, |c| {
                    if !matches!(c.state, CopyState::Here { .. }) {
                        c.state = CopyState::Wanted;
                        c.live = Live::default();
                    }
                });
            }
            _ => {}
        }
        ActResult::Ok
    }

    pub(crate) fn pause_copies(&self) {
        let ids: Vec<_> = lock(&self.copies)
            .iter()
            .filter(|c| c.state == CopyState::Wanted)
            .map(|c| c.id)
            .collect();
        for id in ids {
            self.halt(id, CopyState::Paused);
        }
    }

    /// The mesh went away, or everything rests: nothing is under way any more.
    pub(crate) fn rest_copies(&self) {
        if let Some(mesh) = self.mesh() {
            for f in lock(&self.copies)
                .iter()
                .filter_map(|c| c.live.fetch.as_ref())
            {
                mesh.stop_fetch(f);
            }
        }
        self.copy_wake.notify_one();
    }

    /// Take a copy off the list, with what is private of it.
    pub(crate) fn forget_copy(&self, id: JobId) {
        self.halt(id, CopyState::Cancelled);
        {
            let mut all = lock(&self.copies);
            all.retain(|c| c.id != id);
            self.save_copies(&all);
        }
        self.drop_copy_dir(id);
    }

    /// The folder a copy was made in, once nothing in it is needed. (Not there for downloads.)
    pub(crate) fn drop_copy_dir(&self, id: JobId) {
        let dir = self.copy_dir(id);
        if let Err(e) = std::fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("could not remove {}: {e}", dir.display());
        }
    }

    pub(crate) fn copies_ended(&self) -> Vec<JobId> {
        lock(&self.copies)
            .iter()
            .filter(|c| c.is_ended())
            .map(|c| c.id)
            .collect()
    }
}
