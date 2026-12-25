//! [`Core`]: the engine, the job service and the presenter in the app's process.
//!
//! Lifecycle: [`Core::open`] starts everything and carries on with what was left to do;
//! [`Core::stop`] checkpoints and stops all transfers (the system took the permission to run
//! away); [`Core::resume`] starts them again. In between the list stays usable. A killed
//! process needs no `stop`: the store has the last checkpoint.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ndm_api::{AutomationOptions, EventBus, JobService};
use ndm_automation::{Sample, TimeZone, jiff::Timestamp};
use ndm_engine::{Engine, EngineConfig};
use ndm_proto::{DeleteMode, Event, JobView};
use ndm_store::Store;
use ndm_torrent::{LazySession, TorrentConfig};
use ndm_types::automation::{ConditionDefaults, JobAutomation, JobWindow};
use ndm_types::{JobId, JobRequest, JobState, Source};
use ndm_view::input::{WAIT_POWER, WAIT_START_AT, WAIT_UNMETERED, wait_time};
use ndm_view::{
    AddRequest, Change, Coalescer, FailClass, Input, JobInput, Notice as ViewNotice, Presenter,
    RowId, StateInput, Strings, ViewCtx,
};
use tokio::sync::Notify;

use crate::copies::CopyJob;
use crate::page::{Item, Web};
use crate::publish::{self, Extra, Host, Target};
use crate::records::*;

/// The epoch of the events this file numbers itself (one core, one stream).
const EPOCH: &str = "app";
const TARGET_KEY: &str = "android.target";
/// The torrent session's smallest limit.
const MIN_TORRENT_BPS: u64 = 16_384;

/// Where the core keeps its files.
#[derive(Debug, Clone, uniffi::Record)]
pub struct CoreConfig {
    /// Private folder for the database and the torrent session.
    pub data_dir: String,
    /// Private folder for downloads on their way.
    pub download_dir: String,
    /// The app's version, for the settings screen.
    pub version: String,
    /// The system has a trash for published files (Android 11 and later).
    pub has_trash: bool,
    /// The person ended the app from outside while it was at work: what ran stays paused.
    pub start_paused: bool,
    /// Loopback only, no DHT, no trackers: for tests.
    pub closed_world: bool,
}

/// Told about every change, from a background thread, at most four times a second.
#[uniffi::export(with_foreign)]
pub trait Listener: Send + Sync {
    fn on_list(&self, update: ListUpdate);
    fn on_details(&self, details: Option<Details>);
    fn on_activity(&self, activity: Activity);
    /// Once a second while something moves; `None` when nothing has moved for a minute.
    fn on_speed(&self, speed: Option<Speed>);
    /// The Devices screen, whenever something on it changed.
    fn on_devices(&self, devices: Devices);
    fn on_notice(&self, notice: Notice);
    /// Something went wrong that belongs to no screen.
    fn on_message(&self, text: String);
    /// Settings or ended downloads changed: read them again if they are on screen.
    fn on_changed(&self);
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Presentation state and what was last sent of it.
pub(crate) struct Ui {
    pub(crate) p: Presenter,
    pub(crate) co: Coalescer,
    rows: HashMap<u64, Row>,
    header: Option<Header>,
    ids: Vec<u64>,
    details: Option<Details>,
    pub(crate) activity: Option<Activity>,
    ended: usize,
}

/// The runtime everything runs on. The last one to let go of a [`Core`] may be one of its
/// own tasks, and a runtime must not be shut down from within itself.
struct Rt {
    rt: Option<tokio::runtime::Runtime>,
    /// Lives until every task has ended.
    alive: Arc<()>,
}

impl Rt {
    fn new(rt: tokio::runtime::Runtime) -> Self {
        Self {
            rt: Some(rt),
            alive: Arc::new(()),
        }
    }

    fn spawn<F>(&self, f: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        match &self.rt {
            Some(rt) => rt.spawn(f),
            // Only while it is being dropped, when nobody can call this any more.
            None => tokio::spawn(f),
        }
    }
}

impl Drop for Rt {
    fn drop(&mut self) {
        let (rt, alive) = (self.rt.take(), Arc::clone(&self.alive));
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::spawn(move || {
                drop(rt);
                drop(alive);
            });
        }
    }
}

/// The engine, the queue and the presenter. One per process.
#[derive(uniffi::Object)]
pub struct Core {
    rt: Rt,
    me: std::sync::Weak<Core>,
    pub(crate) cfg: CoreConfig,
    root: PathBuf,
    pub(crate) store: Store,
    pub(crate) engine: Engine,
    service: Mutex<JobService>,
    /// Why nothing may run now (a text for the rows); `None` = running.
    stopped: Mutex<Option<String>>,
    /// Serialises stop and resume.
    life: tokio::sync::Mutex<()>,
    follower: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub(crate) ui: Mutex<Ui>,
    pub(crate) dirty: Arc<Notify>,
    seq: AtomicU64,
    started: Instant,
    extras: Mutex<HashMap<String, Extra>>,
    pub(crate) publishing: Mutex<HashSet<String>>,
    /// Downloads and copies that finished or failed since the start (see `close.rs`).
    pub(crate) ended: AtomicU64,
    /// Held while files are copied, and by whoever removes a job.
    copying: tokio::sync::Mutex<()>,
    /// Held until a new job knows its folder.
    pub(crate) adding: tokio::sync::Mutex<()>,
    pub(crate) host: Arc<dyn Host>,
    pub(crate) listener: Arc<dyn Listener>,
    pub(crate) mesh: Mutex<Option<ndm_mesh::Mesh>>,
    /// This phone's part in downloads done by several devices, while the mesh runs.
    pub(crate) together: Mutex<Option<ndm_together::Together>>,
    /// Serialises starting and ending the mesh.
    pub(crate) mesh_switch: tokio::sync::Mutex<()>,
    pub(crate) devices: Mutex<crate::devices::State>,
    pub(crate) device_wake: Arc<Notify>,
    pub(crate) copies: Mutex<Vec<CopyJob>>,
    pub(crate) copy_wake: Arc<Notify>,
}

impl Drop for Core {
    fn drop(&mut self) {
        if let Some(t) = lock(&self.together).take() {
            t.detach();
        }
    }
}

struct HostConditions(Arc<dyn Host>);

#[async_trait]
impl ndm_automation::Conditions for HostConditions {
    async fn sample(&self) -> Sample {
        let host = Arc::clone(&self.0);
        let c = tokio::task::spawn_blocking(move || host.conditions())
            .await
            .unwrap_or_default();
        Sample {
            metered: c.metered,
            on_battery: c.on_battery,
            battery_percent: c.battery_percent,
        }
    }
}

/// `tracing` output for the system log.
struct LogLine(Arc<dyn Host>);

impl std::io::Write for LogLine {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .log(String::from_utf8_lossy(buf).trim_end().to_owned());
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum OpenError {
    #[error("{reason}")]
    Failed { reason: String },
}

fn open_error(e: impl std::fmt::Display) -> OpenError {
    OpenError::Failed {
        reason: e.to_string(),
    }
}

#[uniffi::export]
impl Core {
    /// Open the database and start. Blocks for the time that takes; call it off the main thread.
    #[uniffi::constructor]
    pub fn open(
        config: CoreConfig,
        host: Arc<dyn Host>,
        listener: Arc<dyn Listener>,
    ) -> Result<Arc<Self>, OpenError> {
        let log = Arc::clone(&host);
        // A second core in one process (tests) keeps the first one's log.
        let _ = tracing_subscriber::fmt()
            .with_env_filter("warn,ndm_ffi=info,ndm_api=info,ndm_engine=info")
            .with_ansi(false)
            .without_time()
            .with_writer(move || LogLine(Arc::clone(&log)))
            .try_init();
        let root = PathBuf::from(&config.download_dir);
        let data = PathBuf::from(&config.data_dir);
        std::fs::create_dir_all(&root).map_err(open_error)?;
        std::fs::create_dir_all(&data).map_err(open_error)?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("ndm")
            .enable_all()
            .build()
            .map_err(open_error)?;
        let store = Store::open(&data.join("ndm.db")).map_err(open_error)?;
        let engine = {
            let _in = rt.enter();
            let cfg = EngineConfig {
                global_bytes_per_sec: ndm_api::load_settings(&store).global_bytes_per_sec,
                no_proxy: config.closed_world,
                ..EngineConfig::default()
            };
            Engine::new(cfg, store.clone()).map_err(open_error)?
        };
        if config.start_paused {
            for job in store.list_jobs().map_err(open_error)? {
                if job.state == JobState::Queued || job.state.is_in_flight() {
                    store
                        .set_state(job.id, &JobState::Paused)
                        .map_err(open_error)?;
                }
            }
        }
        let (service, live) = {
            let _in = rt.enter();
            start_service(&engine, &config, &host).map_err(open_error)?
        };
        let copies = crate::copies::load(&store, config.start_paused);
        let core = Arc::new_cyclic(|me| Core {
            rt: Rt::new(rt),
            me: me.clone(),
            root,
            store,
            engine,
            service: Mutex::new(service),
            stopped: Mutex::new(None),
            life: tokio::sync::Mutex::new(()),
            follower: Mutex::new(None),
            ui: Mutex::new(Ui {
                p: Presenter::with_strings(crate::strings()),
                co: Coalescer::new(),
                rows: HashMap::new(),
                header: None,
                ids: Vec::new(),
                details: None,
                activity: None,
                ended: 0,
            }),
            dirty: Arc::new(Notify::new()),
            seq: AtomicU64::new(0),
            started: Instant::now(),
            extras: Mutex::new(HashMap::new()),
            publishing: Mutex::new(HashSet::new()),
            ended: AtomicU64::new(0),
            copying: tokio::sync::Mutex::new(()),
            adding: tokio::sync::Mutex::new(()),
            mesh: Mutex::new(None),
            together: Mutex::new(None),
            mesh_switch: tokio::sync::Mutex::new(()),
            devices: Mutex::default(),
            device_wake: Arc::new(Notify::new()),
            copies: Mutex::new(copies),
            copy_wake: Arc::new(Notify::new()),
            host,
            listener,
            cfg: config,
        });
        core.finish_all_trash();
        core.follow(live);
        core.rt
            .spawn(flusher(core.me.clone(), Arc::clone(&core.dirty)));
        core.rt.spawn(speedometer(core.me.clone()));
        core.rt.spawn(crate::copies::worker(
            core.me.clone(),
            Arc::clone(&core.copy_wake),
        ));
        core.rt.spawn(crate::devices::worker(
            core.me.clone(),
            Arc::clone(&core.device_wake),
        ));
        Ok(core)
    }

    /// Checkpoint and stop every transfer; they go on with [`Core::resume`]. `reason` is what
    /// the rows say meanwhile.
    pub async fn stop(&self, reason: String) {
        self.on_rt(move |c| async move {
            let _life = c.life.lock().await;
            if lock(&c.stopped).is_some() {
                return;
            }
            *lock(&c.stopped) = Some(reason);
            c.rest_copies();
            let svc = c.svc();
            svc.shutdown().await;
            c.snapshot(&svc);
        })
        .await;
    }

    /// Start again after [`Core::stop`]; does nothing while running.
    pub async fn resume(&self) {
        self.on_rt(|c| async move { c.run_again().await }).await;
    }

    /// The network or the charger changed: look at the waiting downloads now.
    pub async fn refresh_conditions(&self) {
        self.on_rt(|c| async move { c.svc().refresh_conditions().await })
            .await;
    }

    // ------------------------------------------------------------- the list

    pub fn set_filter(&self, filter: Filter) {
        lock(&self.ui).p.set_filter(filter.into());
        self.dirty.notify_one();
    }

    pub fn set_query(&self, query: String) {
        lock(&self.ui).p.set_query(&query);
        self.dirty.notify_one();
    }

    /// Follow one download on the details screen (`None`: the screen is gone).
    pub fn show_details(&self, id: Option<u64>) {
        {
            let mut ui = lock(&self.ui);
            ui.p.select(id.map(RowId));
            ui.details = None;
        }
        self.dirty.notify_one();
    }

    /// The row of a job key (from a notification).
    pub fn row_id(&self, key: &str) -> Option<u64> {
        lock(&self.ui).p.model().row_of(key).map(|r| r.0)
    }

    // -------------------------------------------------------------- actions

    /// Carry out what a person chose. Anything that loses data answers [`ActResult::Ask`]
    /// until `confirmed`.
    pub async fn act(&self, id: u64, action: Action, confirmed: bool) -> ActResult {
        self.on_rt(move |c| async move { c.do_act(RowId(id), action, confirmed).await })
            .await
            .unwrap_or(ActResult::Ok)
    }

    /// The same for a job key, without questions: for notification buttons. A pause that
    /// would start the download over is left out and answered with the reason.
    pub async fn act_on_key(&self, key: String, action: Action) -> ActResult {
        self.on_rt(move |c| async move {
            let row = lock(&c.ui).p.model().row_of(&key);
            match row {
                Some(id) => match c.do_act(id, action, false).await {
                    ActResult::Ask { confirm } => ActResult::Say { text: confirm.body },
                    r => r,
                },
                None => ActResult::Ok,
            }
        })
        .await
        .unwrap_or(ActResult::Ok)
    }

    /// "Pause all" or "Resume all"; returns what to say about downloads left running.
    pub async fn bulk(&self, resume: bool) -> Option<String> {
        self.on_rt(move |c| async move {
            let (keys, note) = {
                let ui = lock(&c.ui);
                if resume {
                    (ui.p.resume_all_keys(), None)
                } else {
                    (ui.p.pause_all_keys(), ui.p.pause_all_note())
                }
            };
            if resume {
                c.run_again().await;
            }
            let svc = c.svc();
            for k in keys {
                if let Ok(id) = k.parse() {
                    if c.copy(id).is_some() {
                        let a = if resume {
                            Action::Resume
                        } else {
                            Action::Pause
                        };
                        c.act_on_copy(id, a).await;
                        continue;
                    }
                    // A job that ended meanwhile cannot be paused: nothing to report.
                    let _ = if resume {
                        svc.resume(id)
                    } else {
                        svc.pause(id).await
                    };
                }
            }
            note
        })
        .await
        .flatten()
    }

    /// Pause whatever runs, also what then has to start over: the person ended NDM from
    /// outside the app, and it must not come back by itself.
    pub async fn pause_everything(&self) {
        self.on_rt(|c| async move {
            c.pause_copies();
            let svc = c.svc();
            for job in svc.store().list_jobs().unwrap_or_default() {
                if job.state == JobState::Queued || job.state.is_in_flight() {
                    let _ = svc.pause(job.id).await;
                }
            }
        })
        .await;
    }

    /// Bring a file back from the trash.
    pub async fn undo_trash(&self, key: String) {
        self.on_rt(move |c| async move {
            let Ok(id) = key.parse::<JobId>() else {
                return;
            };
            let uris = c.extra(&key).uris();
            let host = Arc::clone(&c.host);
            let back = tokio::task::spawn_blocking(move || host.set_trashed(uris, false)).await;
            if back.unwrap_or(false) {
                c.change_extra(id, |x| x.trashed = false);
                c.put_id(id);
            }
        })
        .await;
    }

    /// "Undo" has run out: the download leaves the list for good.
    pub async fn finish_trash(&self, key: String) {
        self.on_rt(move |c| async move {
            if c.extra(&key).trashed {
                let _ = c.forget(&key).await;
            }
        })
        .await;
    }

    /// Play one file of a torrent.
    pub async fn play_file(&self, id: u64, index: u32) -> ActResult {
        self.on_rt(move |c| async move { c.play(RowId(id), Some(index)).await })
            .await
            .unwrap_or(ActResult::Ok)
    }

    /// The tick "Play as soon as possible".
    pub async fn set_play_early(&self, id: u64, on: bool) {
        self.on_rt(move |c| async move {
            if let Some((_, id)) = c.job_of(RowId(id)) {
                c.report(c.svc().set_play_early(id, on).map(|_| ()));
            }
        })
        .await;
    }

    /// Set a torrent's own speed limits ("2M", "500K", empty = none); the error is in words.
    pub async fn set_limits(&self, id: u64, down: String, up: String) -> Option<String> {
        self.on_rt(move |c| async move {
            let read = |t: &str| {
                if t.trim().is_empty() {
                    return Ok(None);
                }
                ndm_types::torrent::parse_rate(t)
            };
            let (Ok(down), Ok(up)) = (read(&down), read(&up)) else {
                return Some(crate::text("details-limit-bad"));
            };
            let (_, id) = c.job_of(RowId(id))?;
            let limits = ndm_proto::SetLimits {
                down_bytes_per_sec: down,
                up_bytes_per_sec: up,
            };
            c.svc()
                .set_limits(id, limits)
                .await
                .err()
                .map(|e| e.to_string())
        })
        .await
        .flatten()
    }

    // -------------------------------------------------------------- history

    pub fn history(&self, filter: HistoryFilter, query: &str) -> History {
        let ui = lock(&self.ui);
        let vm = ui.p.history(filter.into(), query, &ctx());
        let s = ui.p.strings();
        let days = vm
            .groups
            .into_iter()
            .map(|g| HistoryDay {
                title: g.title,
                rows: g.rows.into_iter().map(|r| history_row(s, r)).collect(),
            })
            .collect();
        History {
            chips: vm
                .chips
                .into_iter()
                .map(|(f, label, selected)| HistoryChip {
                    filter: f.into(),
                    label,
                    selected,
                })
                .collect(),
            days,
            total: u32::try_from(vm.total).unwrap_or(u32::MAX),
            empty: vm.empty.map(|text| Empty {
                title: s.t(if vm.total == 0 {
                    "history-empty-title"
                } else {
                    "empty-search-title"
                }),
                text,
                first: vm.total == 0,
            }),
        }
    }

    /// Remove every ended download from the list; finished files stay.
    pub async fn clear_history(&self) {
        self.on_rt(|c| async move {
            let keys = lock(&c.ui)
                .p
                .history(ndm_view::HistoryFilter::All, "", &ctx())
                .all_keys;
            for k in keys {
                if let Err(e) = c.forget(&k).await {
                    c.listener.on_message(e);
                }
            }
        })
        .await;
    }

    /// Download the same link into the same folder again.
    pub async fn download_again(&self, key: String) -> Option<String> {
        self.on_rt(move |c| async move {
            let id: JobId = key.parse().ok()?;
            if let Some(x) = c.copy(id) {
                c.add_copy(x.device, x.device_name, x.job, x.name, x.size)
                    .await;
                return None;
            }
            let request = c.store.get_job(id).ok()?.request;
            let mut again = JobRequest::to_dir(request.source, &c.root);
            again.policy = c.svc().settings().default_policy;
            c.submit_request(again, true, None, c.extra(&key).target)
                .await
                .err()
        })
        .await
        .flatten()
    }

    // ------------------------------------------------------------- settings

    /// The settings screen.
    pub async fn settings(&self) -> Settings {
        self.on_rt(|c| async move { c.settings_now() })
            .await
            .unwrap_or_else(|| self.settings_now())
    }

    /// Change one setting by the id of its field or switch ("true"/"false"); the error is in words.
    pub async fn change_setting(&self, id: String, value: String) -> Option<String> {
        self.on_rt(move |c| async move { c.apply_setting(&id, &value).err() })
            .await
            .flatten()
    }

    /// Where finished files go from now on (`None`: the phone's Downloads).
    pub async fn set_folder(&self, tree_uri: Option<String>, label: String) {
        self.on_rt(move |c| async move {
            let t = match tree_uri {
                Some(u) => Target {
                    tree_uri: Some(u),
                    label,
                },
                None => downloads_target(),
            };
            let saved = serde_json::to_string(&t)
                .map_err(|e| e.to_string())
                .and_then(|j| {
                    c.store
                        .set_setting(TARGET_KEY, &j)
                        .map_err(|e| e.to_string())
                });
            c.report(saved);
            c.listener.on_changed();
        })
        .await;
    }

    /// A new, empty add sheet.
    pub fn new_add_sheet(&self) -> Arc<crate::AddSheet> {
        let d = self.store.condition_defaults().unwrap_or_default();
        self.ask_devices();
        Arc::new(crate::AddSheet::new(
            self.arc(),
            self.root.display().to_string(),
            self.default_target(),
            d.unmetered,
            d.on_power,
        ))
    }

    /// The file list of a torrent in the list.
    pub fn pick_files(&self, id: u64) -> Option<Arc<crate::JobPicker>> {
        let ui = lock(&self.ui);
        let job = ui.p.job(RowId(id))?;
        let picker = ndm_view::picker_of(&job.input)?;
        Some(Arc::new(crate::JobPicker::new(
            self.arc(),
            job.input.key.clone(),
            matches!(job.input.state, StateInput::Done),
            picker,
        )))
    }
}

fn start_service(
    engine: &Engine,
    cfg: &CoreConfig,
    host: &Arc<dyn Host>,
) -> Result<(JobService, ndm_api::Subscription), ndm_api::ServiceError> {
    // A torrent session that was shut down cannot start again: each run gets its own.
    let dir = PathBuf::from(&cfg.data_dir).join("torrent");
    let torrents = if cfg.closed_world {
        TorrentConfig::local(dir)
    } else {
        TorrentConfig::new(dir)
    };
    engine.set_torrent_provider(Arc::new(LazySession::new(torrents)));
    let bus = EventBus::new();
    let sub = bus.subscribe(None);
    let options = AutomationOptions {
        conditions: Arc::new(HostConditions(Arc::clone(host))),
        ..AutomationOptions::default()
    };
    Ok((JobService::start_with(engine.clone(), bus, options)?, sub))
}

/// Sends what changed to the listener, at most every 250 ms (the coalescer's clock).
async fn flusher(core: std::sync::Weak<Core>, dirty: Arc<Notify>) {
    loop {
        // Waiting must not keep the core alive.
        dirty.notified().await;
        let Some(c) = core.upgrade() else { return };
        let wait = lock(&c.ui).co.due_in(c.clock());
        if let Some(ms) = wait.filter(|ms| *ms > 0) {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        let c2 = Arc::clone(&c);
        // The listener is Kotlin code: keep it off the runtime's own threads.
        let _ = tokio::task::spawn_blocking(move || c2.flush()).await;
    }
}

/// Seconds the speed graph covers.
const SPEED_SECS: usize = 60;

/// Remembers the speed once a second for the graph.
async fn speedometer(core: std::sync::Weak<Core>) {
    let mut seen = std::collections::VecDeque::from([0u64; SPEED_SECS]);
    let mut shown = false;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let Some(c) = core.upgrade() else { return };
        let now = lock(&c.ui).p.speed_total();
        seen.pop_front();
        seen.push_back(now);
        let peak = seen.iter().copied().max().unwrap_or(0);
        if peak == 0 && !shown {
            continue;
        }
        shown = peak > 0;
        let speed = shown.then(|| Speed {
            now: ndm_view::format::speed(now),
            peak: crate::text_with(
                "speed-peak",
                HashMap::from([("speed".to_owned(), ndm_view::format::speed(peak))]),
            ),
            bars: seen.iter().map(|v| *v as f32 / peak as f32).collect(),
        });
        let _ = tokio::task::spawn_blocking(move || c.listener.on_speed(speed)).await;
    }
}

pub(crate) fn ctx() -> ViewCtx {
    let now = Timestamp::now();
    ViewCtx {
        other_devices: false,
        now_ms: now.as_millisecond(),
        utc_offset_min: TimeZone::system().to_offset(now).seconds() / 60,
        home: None,
    }
}

fn downloads_target() -> Target {
    Target {
        tree_uri: None,
        label: crate::text("folder-downloads"),
    }
}

fn item(s: &Strings, action: Action) -> ActionItem {
    use ndm_view::Action as V;
    let id = match action {
        Action::Open => "history-action-open",
        Action::Share => "action-share",
        Action::Play => V::Play.label_id(),
        Action::Pause => V::Pause.label_id(),
        Action::Resume => V::Resume.label_id(),
        Action::StartNow => V::StartNow.label_id(),
        Action::Cancel => V::Cancel.label_id(),
        Action::Remove => V::Remove.label_id(),
        Action::ShowInFolder => V::ShowInFolder.label_id(),
        Action::TryAgain => V::TryAgain.label_id(),
        Action::MoveToTrash => V::MoveToTrash.label_id(),
        Action::DeletePermanently => V::DeletePermanently.label_id(),
        Action::UseAllDevices => V::UseAllDevices.label_id(),
        Action::OnlyThisDevice => V::OnlyThisDevice.label_id(),
    };
    ActionItem {
        action,
        label: s.t(id),
        danger: action == Action::DeletePermanently,
    }
}

/// The shared menu as it makes sense on a phone. The partial file is private, so "Remove"
/// is the only way to end an unfinished download; the trash is MediaStore's.
fn menu(
    s: &Strings,
    actions: &[ndm_view::Action],
    done: bool,
    files: usize,
    media_store: bool,
) -> Vec<ActionItem> {
    let mut v = Vec::new();
    if done {
        // Several files have no one app to open them: "Show in folder" is there for that.
        if files == 1 {
            v.push(item(s, Action::Open));
        }
        v.push(item(s, Action::Share));
    }
    for a in actions {
        let a = Action::from(*a);
        let keep = match a {
            Action::MoveToTrash => done && media_store,
            Action::DeletePermanently => done,
            _ => true,
        };
        if keep {
            v.push(item(s, a));
        }
    }
    v
}

fn history_row(s: &Strings, r: ndm_view::HistoryRow) -> HistoryRow {
    use ndm_view::HistoryAction as H;
    HistoryRow {
        id: r.id.0,
        key: r.key,
        name: r.name,
        kind: r.kind.into(),
        detail: r.detail,
        outcome: match r.outcome {
            ndm_view::Outcome::Done => Outcome::Done,
            ndm_view::Outcome::Failed => Outcome::Failed,
            ndm_view::Outcome::Cancelled => Outcome::Cancelled,
        },
        outcome_text: r.outcome_text,
        actions: r
            .actions
            .iter()
            .filter_map(|a| {
                let action = match a {
                    H::Open => HistoryAction::Open,
                    H::ShowInFolder => HistoryAction::ShowInFolder,
                    H::CopyLink => HistoryAction::CopyLink,
                    H::DownloadAgain => HistoryAction::DownloadAgain,
                    H::Remove => HistoryAction::Remove,
                    // The app's own copy, which a check would read, is gone by then.
                    H::CheckAgain => return None,
                };
                Some(HistoryItem {
                    action,
                    label: s.t(a.label_id()),
                })
            })
            .collect(),
        link: r.link,
    }
}

pub(crate) fn is_active(s: &StateInput) -> bool {
    matches!(
        s,
        StateInput::Queued
            | StateInput::Resolving
            | StateInput::Transferring
            | StateInput::Verifying
            | StateInput::Materialising
    )
}

fn is_moving(s: &StateInput) -> bool {
    is_active(s) && *s != StateInput::Queued
}

fn permille(i: &JobInput) -> Option<u32> {
    let total = i.size.filter(|t| *t > 0)?;
    u32::try_from(u128::from(i.bytes_done.min(total)) * 1000 / u128::from(total)).ok()
}

impl Core {
    pub(crate) fn arc(&self) -> Arc<Core> {
        // `self` is behind the only strong references there are.
        self.me
            .upgrade()
            .unwrap_or_else(|| unreachable!("the core is in use"))
    }

    /// Run on the core's runtime. UniFFI polls futures on threads of its own.
    pub(crate) async fn on_rt<F, T, Fut>(&self, f: F) -> Option<T>
    where
        F: FnOnce(Arc<Core>) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        match self.rt.spawn(f(self.arc())).await {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::error!("a command failed: {e}");
                None
            }
        }
    }

    pub(crate) fn weak(&self) -> std::sync::Weak<Core> {
        self.me.clone()
    }

    pub(crate) fn spawn<F>(&self, f: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.rt.spawn(f)
    }

    pub(crate) fn root(&self) -> &std::path::Path {
        &self.root
    }

    pub(crate) fn data_dir(&self) -> PathBuf {
        PathBuf::from(&self.cfg.data_dir)
    }

    pub(crate) fn closed_world(&self) -> bool {
        self.cfg.closed_world
    }

    pub(crate) fn is_stopped(&self) -> bool {
        lock(&self.stopped).is_some()
    }

    pub(crate) fn svc(&self) -> JobService {
        lock(&self.service).clone()
    }

    fn clock(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn report<E: std::fmt::Display>(&self, r: Result<(), E>) {
        if let Err(e) = r {
            self.listener.on_message(e.to_string());
        }
    }

    pub(crate) async fn run_again(&self) {
        let _life = self.life.lock().await;
        if lock(&self.stopped).is_none() {
            return;
        }
        match start_service(&self.engine, &self.cfg, &self.host) {
            Ok((svc, sub)) => {
                *lock(&self.service) = svc;
                *lock(&self.stopped) = None;
                self.follow(sub);
                self.copy_wake.notify_one();
            }
            Err(e) => self.listener.on_message(e.to_string()),
        }
    }

    // --------------------------------------------------------- events -> list

    /// Show the current service's jobs and follow its events.
    fn follow(&self, sub: ndm_api::Subscription) {
        let svc = self.svc();
        self.snapshot(&svc);
        let me = self.me.clone();
        let mut live = sub.live;
        let task = self.rt.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                let ev = live.recv().await;
                let Some(c) = me.upgrade() else { return };
                match ev {
                    Ok(env) => c.on_event(&env),
                    Err(RecvError::Lagged(_)) => c.snapshot(&svc),
                    Err(RecvError::Closed) => return,
                }
            }
        });
        if let Some(old) = lock(&self.follower).replace(task) {
            old.abort();
        }
    }

    pub(crate) fn push(&self, change: Change) {
        // Numbered under the lock: the model drops what comes out of order.
        let mut ui = lock(&self.ui);
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        ui.co.push(Input::Event {
            epoch: EPOCH.into(),
            seq,
            change,
        });
        drop(ui);
        self.dirty.notify_one();
    }

    fn snapshot(&self, svc: &JobService) {
        let jobs = match svc.list() {
            Ok((_, jobs)) => jobs,
            Err(e) => {
                self.listener.on_message(e.to_string());
                return;
            }
        };
        let mut inputs: Vec<_> = jobs.iter().filter_map(|j| self.input_of(j)).collect();
        inputs.extend(self.copy_inputs());
        let mut ui = lock(&self.ui);
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        ui.co.push(Input::Snapshot {
            epoch: EPOCH.into(),
            seq,
            jobs: inputs,
        });
        drop(ui);
        self.dirty.notify_one();
    }

    fn on_event(&self, env: &ndm_proto::EventEnvelope) {
        match &env.event {
            Event::JobAdded { job } | Event::JobChanged { job } => self.put(job),
            Event::JobProgress { progress } => self.push(Change::Progress(progress.into())),
            Event::JobRemoved { id } => self.push(Change::Removed(id.to_string())),
            _ => self.listener.on_changed(),
        }
    }

    fn put(&self, job: &JobView) {
        match self.input_of(job) {
            Some(i) => self.push(Change::Changed(Box::new(i))),
            None => self.push(Change::Removed(job.id.to_string())),
        }
    }

    pub(crate) fn put_id(&self, id: JobId) {
        if let Some(c) = self.copy(id) {
            self.put_copy(&c);
        } else if let Ok(job) = self.svc().get(id) {
            self.put(&job);
        }
    }

    pub(crate) fn extra(&self, key: &str) -> Extra {
        let mut all = lock(&self.extras);
        if let Some(x) = all.get(key) {
            return x.clone();
        }
        let x = key
            .parse()
            .ok()
            .and_then(|id| Extra::load(&self.store, id))
            .unwrap_or_else(|| Extra {
                target: downloads_target(),
                ..Extra::default()
            });
        all.insert(key.to_owned(), x.clone());
        x
    }

    pub(crate) fn change_extra(&self, id: JobId, f: impl FnOnce(&mut Extra)) {
        let mut x = self.extra(&id.to_string());
        f(&mut x);
        x.save(&self.store, id);
        lock(&self.extras).insert(id.to_string(), x);
    }

    /// A job as the list shows it: a finished file counts as finished once it is where the
    /// person can find it, and folders are called what the person calls them.
    fn input_of(&self, job: &JobView) -> Option<JobInput> {
        let mut i = JobInput::from(job);
        self.dress(job.id, &mut i).then_some(i)
    }

    /// [`Core::input_of`] for anything in the list. False: it is hidden (in the trash).
    pub(crate) fn dress(&self, id: JobId, i: &mut JobInput) -> bool {
        let x = self.extra(&id.to_string());
        if x.trashed {
            return false;
        }
        let done = i.state == StateInput::Done;
        i.dest_dir = x.target.label.clone();
        if let Some(t) = &mut i.torrent {
            for f in &mut t.files {
                let there = x.files.iter().any(|p| p.index == Some(f.index));
                f.selected |= there && done;
            }
        }
        if let Some(r) = &mut i.receipt {
            r.path = x.shown_path();
            if x.files.iter().any(|f| f.index.is_some()) {
                r.size = x.files.iter().map(|f| f.size).sum();
                r.files.extend(x.files.iter().filter_map(|f| f.index));
            }
        }
        if done && !x.done {
            i.state = match &x.error {
                Some(message) => StateInput::Failed {
                    class: FailClass::Local,
                    message: message.clone(),
                },
                None => {
                    self.publish(id);
                    StateInput::Materialising
                }
            };
        } else if let Some(why) = lock(&self.stopped).as_ref().filter(|_| is_active(&i.state)) {
            i.state = StateInput::Waiting(why.clone());
            i.speed_bps = 0;
        }
        true
    }

    /// Copy a finished job's files out, in the background, one job at a time.
    fn publish(&self, id: JobId) {
        let key = id.to_string();
        if !lock(&self.publishing).insert(key.clone()) {
            return;
        }
        let c = self.arc();
        self.rt.spawn(async move {
            // A tiny file can be there before its job knows its folder.
            drop(c.adding.lock().await);
            let _copying = c.copying.lock().await;
            let me = Arc::clone(&c);
            let done = tokio::task::spawn_blocking(move || {
                let (root, receipt) = me.finished(id)?;
                let lost = crate::text("publish-lost");
                Some(publish::publish(
                    me.host.as_ref(),
                    &me.store,
                    &root,
                    id,
                    &receipt,
                    &lost,
                ))
            })
            .await
            .ok()
            .flatten();
            if let Some(x) = done {
                if x.done {
                    c.drop_copy_dir(id);
                }
                lock(&c.extras).insert(key.clone(), x);
            }
            lock(&c.publishing).remove(&key);
            c.put_id(id);
        });
    }

    // --------------------------------------------------------- list -> Kotlin

    fn flush(&self) {
        let ctx = ViewCtx {
            other_devices: self.has_other_devices(),
            ..ctx()
        };
        let mut notices = Vec::new();
        let (list, details, activity, ended_changed);
        {
            let mut guard = lock(&self.ui);
            let ui = &mut *guard;
            if let Some(inputs) = ui.co.poll(self.clock()) {
                ui.p.apply(inputs);
            }
            for n in ui.p.take_notices() {
                notices.push(self.notice(ui.p.strings(), n));
            }
            self.ended
                .fetch_add(notices.len() as u64, Ordering::Relaxed);
            list = self.list_update(ui, &ctx);
            let d = self.details_now(ui, &ctx);
            details = (d != ui.details).then(|| {
                ui.details.clone_from(&d);
                d
            });
            let a = self.activity_now(ui, &ctx);
            activity = (ui.activity.as_ref() != Some(&a)).then(|| {
                ui.activity = Some(a.clone());
                a
            });
            let ended = ui.p.count(ndm_view::Filter::Done)
                + ui.p.count(ndm_view::Filter::Failed)
                + ui.p.count(ndm_view::Filter::Paused) * 100_000;
            ended_changed = ended != ui.ended;
            ui.ended = ended;
        }
        if let Some(l) = list {
            self.listener.on_list(l);
        }
        if let Some(d) = details {
            self.listener.on_details(d);
        }
        if let Some(a) = activity {
            self.listener.on_activity(a);
        }
        if ended_changed {
            self.listener.on_changed();
        }
        for n in notices {
            self.listener.on_notice(n);
        }
        if lock(&self.ui).co.has_pending() {
            self.dirty.notify_one();
        }
    }

    fn notice(&self, s: &Strings, n: ViewNotice) -> Notice {
        match n {
            ViewNotice::Finished { name, folder } => Notice {
                ok: true,
                title: s.t("notify-done-title"),
                text: s.f(
                    "notify-body-done",
                    &[("name", name.into()), ("folder", folder.into())],
                ),
            },
            ViewNotice::Failed { name, reason } => Notice {
                ok: false,
                title: s.t("notify-failed-title"),
                text: match self.copy_error_named(&name) {
                    Some(why) => format!("{name}: {why}"),
                    None => s.f(
                        "notify-body-failed",
                        &[("name", name.into()), ("reason", reason.into())],
                    ),
                },
            },
        }
    }

    fn list_update(&self, ui: &mut Ui, ctx: &ViewCtx) -> Option<ListUpdate> {
        let s = ui.p.strings();
        let bulk = ui.p.bulk();
        let total = ui.p.count(ndm_view::Filter::All);
        let header = Header {
            summary: ui.p.summary_count(),
            active: u32::try_from(ui.p.count(ndm_view::Filter::Downloading)).unwrap_or(u32::MAX),
            filters: ui
                .p
                .filters()
                .into_iter()
                .map(|f| FilterChip {
                    filter: f.filter.into(),
                    label: f.label,
                    count: f.count as u64,
                    count_text: f.count_text,
                    selected: f.selected,
                })
                .collect(),
            bulk: Bulk {
                resume: bulk.action == ndm_view::Bulk::Resume,
                label: bulk.label,
                disabled: bulk.disabled,
            },
            empty: ui.p.empty_text().map(|text| Empty {
                title: s.t(if total == 0 {
                    "empty-all-title"
                } else if ui.p.query().trim().is_empty() {
                    "empty-filter-title"
                } else {
                    "empty-search-title"
                }),
                text,
                first: total == 0,
            }),
        };
        let mut ids = Vec::with_capacity(ui.p.visible_len());
        let mut changed = Vec::new();
        for ix in 0..ui.p.visible_len() {
            let Some(id) = ui.p.id_at(ix) else { continue };
            let (Some(job), Some(vm)) = (ui.p.job(id), ui.p.row(ix, ctx)) else {
                continue;
            };
            ids.push(id.0);
            let row = self.row(s, job, vm);
            if ui.rows.get(&id.0) != Some(&row) {
                ui.rows.insert(id.0, row.clone());
                changed.push(row);
            }
        }
        let model = ui.p.model();
        ui.rows.retain(|id, _| model.get(RowId(*id)).is_some());
        let new_ids = (ids != ui.ids || ui.header.is_none()).then(|| ids.clone());
        if new_ids.is_none() && changed.is_empty() && ui.header.as_ref() == Some(&header) {
            return None;
        }
        ui.ids = ids;
        ui.header = Some(header.clone());
        Some(ListUpdate {
            header,
            ids: new_ids,
            changed,
        })
    }

    fn row(&self, s: &Strings, job: &ndm_view::Job, vm: ndm_view::RowVm) -> Row {
        let i = &job.input;
        let x = self.extra(&i.key);
        let done = matches!(i.state, StateInput::Done);
        let act = |a: Option<ndm_view::Action>| a.map(|a| item(s, a.into()));
        Row {
            id: vm.id.0,
            key: i.key.clone(),
            name: vm.name,
            kind: vm.kind.into(),
            secondary: self
                .own_error(&i.key)
                .unwrap_or_else(|| runs(&vm.secondary)),
            figure: vm.figure,
            speed: vm.speed,
            percent: vm.percent,
            segments: segments(&vm.segments),
            show_bar: vm.show_bar,
            moving: is_moving(&i.state),
            // Copying out cannot be paused.
            toggle: act(vm.toggle).filter(|_| i.state != StateInput::Materialising),
            play: vm.play,
            menu: menu(s, &vm.menu, done, x.files.len(), self.can_trash(&x)),
            fix: act(vm.fix),
            label: vm.label,
        }
    }

    fn details_now(&self, ui: &Ui, ctx: &ViewCtx) -> Option<Details> {
        let s = ui.p.strings();
        let d = ui.p.details(ctx)?;
        let i = &ui.p.job(d.id)?.input;
        let x = self.extra(&i.key);
        let done = matches!(i.state, StateInput::Done);
        let mut actions: Vec<ActionItem> = d
            .actions
            .iter()
            .filter(|_| i.state != StateInput::Materialising)
            .map(|a| item(s, (*a).into()))
            .collect();
        if done {
            actions.insert(0, item(s, Action::Share));
            if x.files.len() == 1 {
                actions.insert(0, item(s, Action::Open));
            }
        }
        // What has a button of its own is not repeated in the menu.
        let menu = menu(s, &d.menu, done, x.files.len(), self.can_trash(&x))
            .into_iter()
            .filter(|m| !actions.iter().any(|a| a.action == m.action))
            .collect();
        Some(Details {
            id: d.id.0,
            key: i.key.clone(),
            title: d.title,
            kind: d.kind.into(),
            subtitle: d.subtitle,
            big: d.big,
            state: self.own_error(&i.key).unwrap_or_else(|| runs(&d.state)),
            moving: is_moving(&i.state),
            parts_summary: d.parts_summary,
            segments: segments(&d.segments),
            parts: d
                .parts
                .into_iter()
                .map(|p| PartBar {
                    label: p.label,
                    percent: p.percent,
                    fill: p.fill,
                    who: p.who.into(),
                })
                .collect(),
            pieces: d
                .pieces
                .iter()
                .map(|p| match p {
                    ndm_view::Piece::Finished => Piece::Finished,
                    ndm_view::Piece::InFlight => Piece::InFlight,
                    ndm_view::Piece::Peer => Piece::Peer,
                    ndm_view::Piece::Empty => Piece::Empty,
                })
                .collect(),
            pieces_label: d.pieces_label,
            facts: d
                .facts
                .into_iter()
                .map(|f| Fact {
                    label: f.label,
                    value: f.value,
                    tone: f.tone.into(),
                    mono: f.mono,
                })
                .collect(),
            hashes: d
                .hashes
                .into_iter()
                .map(|h| HashLine {
                    label: h.label,
                    short: h.short,
                    full: h.full,
                })
                .collect(),
            play: d.play,
            play_early: d.play_early,
            server_note: d.server_note,
            actions,
            menu,
            publisher: runs(&d.publisher),
            files: d
                .files
                .into_iter()
                .map(|f| FileLine {
                    index: f.index,
                    name: f.name,
                    size: f.size,
                    percent: f.percent,
                    fill: f.fill,
                    first: f.first,
                    playable: f.playable,
                })
                .collect(),
            files_more: d.files_more,
            files_button: d.files_button,
            files_summary: d.files_summary,
            limits: d.limits.map(|l| Limits {
                down_label: l.down_label,
                up_label: l.up_label,
                down: l.down,
                up: l.up,
                placeholder: l.placeholder,
                editable: l.editable,
            }),
        })
    }

    fn activity_now(&self, ui: &Ui, ctx: &ViewCtx) -> Activity {
        let mut a = Activity {
            summary: ui.p.summary(),
            ..Activity::default()
        };
        a.mesh_transfer = self.wants_mesh();
        let (mut last, mut paused, mut unknown) = (None, None, false);
        for j in ui.p.model().iter() {
            let i = &j.input;
            match &i.state {
                s if is_active(s) => {
                    a.active += 1;
                    // Others are fetching parts of it.
                    let shared = i.together.as_ref().is_some_and(|t| t.devices.len() > 1);
                    a.mesh_transfer |= shared;
                    last = Some(j);
                    match i.size {
                        Some(t) => a.bytes_left += t.saturating_sub(i.bytes_done),
                        None => unknown = true,
                    }
                }
                StateInput::Paused => {
                    if paused
                        .is_none_or(|p: &ndm_view::Job| p.input.updated_at_ms < i.updated_at_ms)
                    {
                        paused = Some(j);
                    }
                }
                StateInput::Waiting(why) => {
                    a.wake.unmetered |= why == WAIT_UNMETERED;
                    a.wake.charging |= why == WAIT_POWER;
                    a.stopped_with_work |= lock(&self.stopped).as_ref() == Some(why);
                    if let Some(at) = wait_time(why, WAIT_START_AT) {
                        a.wake.at_ms = Some(a.wake.at_ms.map_or(at, |o| o.min(at)));
                    }
                }
                _ => {}
            }
        }
        if unknown {
            a.bytes_left = 0;
        }
        let brief = |j: &ndm_view::Job| {
            let vm = ndm_view::row::row_vm(j, ui.p.strings(), ctx);
            // The state is the last run of the line; what is before it is the host.
            let state = vm.secondary.last().map_or("", |r| r.text.as_str());
            let text = [vm.figure.as_str(), vm.speed.as_str(), state]
                .iter()
                .filter(|t| !t.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(" \u{b7} ");
            ActiveJob {
                id: j.id.0,
                key: j.input.key.clone(),
                name: vm.name,
                text,
                permille: permille(&j.input),
                can_pause: j.input.state != StateInput::Materialising
                    && !ndm_view::row::pause_starts_over(&j.input),
            }
        };
        if a.active == 1 {
            a.only = last.map(brief);
        }
        if a.active == 0 {
            a.paused = paused.map(brief);
        }
        a
    }

    // -------------------------------------------------------------- commands

    /// Files in the phone's Downloads can go to the system's trash; a chosen folder has none.
    fn can_trash(&self, x: &Extra) -> bool {
        self.cfg.has_trash && x.target.tree_uri.is_none()
    }

    /// What went wrong with a copy, in place of the words for downloads.
    fn own_error(&self, key: &str) -> Option<Vec<Run>> {
        self.copy_error(key).map(|text| {
            vec![Run {
                text,
                tone: Tone::Danger,
            }]
        })
    }

    fn copy_error_named(&self, name: &str) -> Option<String> {
        let key = lock(&self.copies)
            .iter()
            .rfind(|c| c.name == name)
            .map(|c| c.id.to_string())?;
        self.copy_error(&key)
    }

    fn job_of(&self, row: RowId) -> Option<(String, JobId)> {
        let ui = lock(&self.ui);
        let key = ui.p.key_of(row)?.clone();
        let id = key.parse().ok()?;
        Some((key, id))
    }

    async fn do_act(&self, row: RowId, action: Action, confirmed: bool) -> ActResult {
        let Some((key, id)) = self.job_of(row) else {
            return ActResult::Ok;
        };
        if !confirmed && let Some(confirm) = self.question(row, action) {
            return ActResult::Ask { confirm };
        }
        let x = self.extra(&key);
        let r = match action {
            Action::Open => {
                return match x.files.as_slice() {
                    [one] => ActResult::Open {
                        target: publish::open_target(one),
                    },
                    _ => ActResult::Folder {
                        tree_uri: x.target.tree_uri.unwrap_or_default(),
                    },
                };
            }
            Action::Share => {
                return ActResult::Share {
                    targets: x.targets(),
                };
            }
            Action::ShowInFolder => {
                return ActResult::Folder {
                    tree_uri: x.target.tree_uri.unwrap_or_default(),
                };
            }
            Action::Play => return self.play(row, None).await,
            Action::MoveToTrash => return self.trash(&key, id, x).await,
            Action::Pause
            | Action::Cancel
            | Action::Resume
            | Action::StartNow
            | Action::TryAgain
                if x.error.is_none() && self.copy(id).is_some() =>
            {
                return self.act_on_copy(id, action).await;
            }
            Action::Pause => self.svc().pause(id).await.map(|_| ()),
            Action::Cancel => self.svc().cancel(id).await.map(|_| ()),
            Action::TryAgain if x.error.is_some() => {
                self.change_extra(id, |x| x.error = None);
                self.put_id(id);
                Ok(())
            }
            Action::Resume | Action::TryAgain | Action::StartNow => {
                self.run_again().await;
                self.svc().start_now(id).map(|_| ())
            }
            Action::UseAllDevices => {
                let all = Some(ndm_types::Together::default());
                self.svc().set_helpers(id, all).map(|_| ())
            }
            Action::OnlyThisDevice => self.svc().set_helpers(id, None).map(|_| ()),
            Action::Remove => {
                return match self.forget(&key).await {
                    Ok(()) => ActResult::Ok,
                    Err(text) => ActResult::Say { text },
                };
            }
            Action::DeletePermanently => {
                let (host, uris) = (Arc::clone(&self.host), x.uris());
                let gone = tokio::task::spawn_blocking(move || host.remove(uris))
                    .await
                    .unwrap_or(false);
                if !gone {
                    return ActResult::Say {
                        text: crate::text("delete-failed"),
                    };
                }
                return match self.forget(&key).await {
                    Ok(()) => ActResult::Ok,
                    Err(text) => ActResult::Say { text },
                };
            }
        };
        match r {
            Ok(()) => ActResult::Ok,
            Err(e) => ActResult::Say {
                text: e.to_string(),
            },
        }
    }

    /// What to ask first: the same questions as on the desktop.
    fn question(&self, row: RowId, action: Action) -> Option<Confirm> {
        let ui = lock(&self.ui);
        let s = ui.p.strings();
        let job = ui.p.job(row)?;
        let i = &job.input;
        let done = matches!(i.state, StateInput::Done);
        let name = || ("name", job.name().into());
        let ask = |what: &str, body: String, danger: bool| Confirm {
            title: s.t(&format!("confirm-{what}-title")),
            body,
            yes: s.t(&format!("confirm-{what}-yes")),
            no: s.t(&format!("confirm-{what}-no")),
            danger,
        };
        match action {
            Action::Pause if ndm_view::row::pause_starts_over(i) => Some(ask(
                "pause",
                s.f(
                    "confirm-pause-body",
                    &[
                        name(),
                        ("size", ndm_view::format::size(i.bytes_done).into()),
                    ],
                ),
                true,
            )),
            Action::Remove if ndm_view::row::remove_needs_confirm(&i.state) => Some(ask(
                "remove",
                s.f("confirm-remove-unfinished", &[name()]),
                true,
            )),
            Action::DeletePermanently => Some(ask(
                "delete",
                s.f(
                    if done {
                        "confirm-delete-done"
                    } else {
                        "confirm-delete-unfinished"
                    },
                    &[name()],
                ),
                true,
            )),
            _ => None,
        }
    }

    async fn play(&self, row: RowId, file: Option<u32>) -> ActResult {
        let Some((key, id)) = self.job_of(row) else {
            return ActResult::Ok;
        };
        let x = self.extra(&key);
        let published = match file {
            Some(_) => x.files.iter().find(|f| f.index == file),
            None => x
                .files
                .iter()
                .filter(|f| ndm_types::media::is_playable(&f.path))
                .max_by(|a, b| {
                    // The first of the large ones: not a sample, and episode 1 of a season.
                    let big = |f: &publish::Published| {
                        let most = x.files.iter().map(|f| f.size).max().unwrap_or(0);
                        f.size >= most / 2
                    };
                    big(a)
                        .cmp(&big(b))
                        .then_with(|| ndm_types::media::by_path(&b.path, &a.path))
                }),
        };
        if let Some(f) = published {
            return ActResult::Open {
                target: publish::open_target(f),
            };
        }
        match self.svc().play(id, file).await {
            Ok(l) => ActResult::Open {
                target: OpenTarget {
                    uri: l.url,
                    name: l.name,
                    mime: Some(l.media_type),
                },
            },
            Err(e) => ActResult::Say {
                text: e.to_string(),
            },
        }
    }

    async fn trash(&self, key: &str, id: JobId, x: Extra) -> ActResult {
        let (host, uris) = (Arc::clone(&self.host), x.uris());
        let ok = tokio::task::spawn_blocking(move || host.set_trashed(uris, true))
            .await
            .unwrap_or(false);
        if !ok {
            return ActResult::Say {
                text: crate::text("trash-failed"),
            };
        }
        self.change_extra(id, |x| x.trashed = true);
        self.push(Change::Removed(key.to_owned()));
        ActResult::Trashed {
            key: key.to_owned(),
            text: crate::text("bar-trashed"),
        }
    }

    /// Jobs whose "Undo" was never answered because the process ended.
    fn finish_all_trash(&self) {
        let Ok(jobs) = self.store.list_jobs() else {
            return;
        };
        let c = self.arc();
        let keys: Vec<String> = jobs
            .iter()
            .map(|j| j.id.to_string())
            .chain(c.copies_ended().iter().map(ToString::to_string))
            .filter(|k| c.extra(k).trashed)
            .collect();
        self.rt.spawn(async move {
            for k in keys {
                let _ = c.forget(&k).await;
            }
        });
    }

    /// Take a job off the list. Published files stay; anything private goes with it.
    async fn forget(&self, key: &str) -> Result<(), String> {
        let id: JobId = key.parse().map_err(|e| format!("{e}"))?;
        let _copying = self.copying.lock().await;
        let x = self.extra(key);
        let finished = self.finished(id);
        if self.copy(id).is_some() {
            self.forget_copy(id);
        } else {
            self.svc()
                .delete(id, DeleteMode::ListOnly)
                .await
                .map_err(|e| e.to_string())?;
        }
        if !x.done {
            if let Some((root, r)) = finished {
                publish::remove_local(&root, &r);
            }
            if let Some((_, uri)) = x.started {
                self.host.remove(vec![uri]);
            }
        }
        Extra::forget(&self.store, id);
        lock(&self.extras).remove(key);
        // Where its files were, and a copy's own list, went after the job itself.
        if let Err(e) = self.store.sweep() {
            tracing::warn!(job = %id, "could not empty the database's log: {e}");
        }
        // The service announces the removal, except for a job that was hidden before.
        self.push(Change::Removed(key.to_owned()));
        Ok(())
    }

    pub(crate) fn default_target(&self) -> Target {
        self.store
            .get_setting(TARGET_KEY)
            .ok()
            .flatten()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(downloads_target)
    }

    /// Submit what the add sheet collected, here or on another device; answers with what to
    /// say about it, if anything.
    pub(crate) async fn submit(
        &self,
        r: AddRequest,
        torrent: Option<Vec<u8>>,
        web: Web,
        target: Target,
        device: Option<String>,
    ) -> Result<Option<String>, String> {
        let mut source = source_of(&r.url, torrent.as_deref())?;
        if let Source::Torrent { select, first, .. } = &mut source {
            *select = r.select.clone();
            *first = r.first.clone();
        }
        self.submit_source(&r, source, &web, target, device).await
    }

    /// Everything ticked on a web page, one download each. What cannot be added does not
    /// hold up the rest.
    pub(crate) async fn submit_page(
        &self,
        r: AddRequest,
        items: Vec<Item>,
        target: Target,
        device: Option<String>,
    ) -> Result<Option<String>, String> {
        let one = items.len() == 1;
        let (mut added, mut failed, mut why, mut note) = (0_usize, 0_usize, String::new(), None);
        for mut item in items {
            let done = match item.source().await {
                Ok(source) => {
                    self.submit_source(&r, source, &item.web, target.clone(), device.clone())
                        .await
                }
                Err(e) => Err(e),
            };
            match done {
                Ok(n) => {
                    added += 1;
                    note = n;
                }
                Err(e) => {
                    failed += 1;
                    why = e;
                }
            }
        }
        let s = crate::shared_strings();
        match (added, failed) {
            (0, _) => Err(why),
            (_, 0) if one => Ok(note),
            (_, 0) => Ok(Some(s.f("page-added", &[("n", added.into())]))),
            _ => Ok(Some(s.f(
                "page-added-some",
                &[
                    ("n", added.into()),
                    ("failed", failed.into()),
                    ("reason", why.into()),
                ],
            ))),
        }
    }

    pub(crate) async fn submit_source(
        &self,
        r: &AddRequest,
        source: Source,
        web: &Web,
        target: Target,
        device: Option<String>,
    ) -> Result<Option<String>, String> {
        let together = device.as_deref() == Some(crate::devices::ALL_DEVICES);
        if let Some(device) = device.filter(|_| !together) {
            // Its own download folder, its own settings.
            let mut req = JobRequest::to_dir(source, "");
            web.apply(&mut req);
            return self.submit_to(&device, req).await.map(Some);
        }
        let mut req = JobRequest::to_dir(source, &self.root);
        web.apply(&mut req);
        req.policy = self.svc().settings().default_policy;
        // Shared parts come from all over the file.
        req.policy.play_early |= r.play_early && !together;
        if together {
            req.policy.together = Some(ndm_types::Together::default());
        }
        let s = &r.schedule;
        let auto = JobAutomation {
            start_at_ms: s.at_minutes.and_then(|m| {
                ndm_automation::next_clock_time(m, &TimeZone::system(), Timestamp::now())
                    .map(Timestamp::as_millisecond)
            }),
            window: JobWindow::None,
            unmetered: s.unmetered,
            on_power: s.on_power,
        };
        let created = self.submit_request(req, false, Some(auto), target).await?;
        Ok((!created).then(|| crate::text("add-exists")))
    }

    async fn submit_request(
        &self,
        req: JobRequest,
        force: bool,
        auto: Option<JobAutomation>,
        target: Target,
    ) -> Result<bool, String> {
        self.run_again().await;
        let adding = self.adding.lock().await;
        let done = self
            .svc()
            .submit_with(req, force, auto)
            .await
            .map_err(|e| e.to_string())?;
        let id = done.job.id;
        if done.created {
            self.change_extra(id, |x| x.target = target);
        }
        drop(adding);
        self.put_id(id);
        Ok(done.created)
    }

    pub(crate) async fn inspect(
        &self,
        link: &str,
        torrent: Option<Vec<u8>>,
    ) -> Result<(String, Vec<ndm_view::PickFile>, bool), String> {
        self.run_again().await;
        let source = source_of(link, torrent.as_deref())?;
        let info = self
            .svc()
            .inspect_torrent(&source)
            .await
            .map_err(|e| e.to_string())?;
        let files = info
            .files
            .iter()
            .map(|f| ndm_view::PickFile {
                index: f.index,
                path: f.path.clone(),
                size: f.size,
                selected: true,
                first: false,
                there: false,
            })
            .collect();
        Ok((info.name, files, info.private))
    }

    /// The choice made in the file list of a torrent in the list.
    pub(crate) async fn select_files(
        &self,
        key: &str,
        finished: bool,
        p: &ndm_view::Picker,
    ) -> Result<(), String> {
        let id: JobId = key.parse().map_err(|e| format!("{e}"))?;
        self.run_again().await;
        // The published files are no longer where the engine looks: ask for the others only.
        let files = if finished { p.missing() } else { p.selection() };
        if finished {
            self.change_extra(id, |x| x.done = false);
        }
        let r = self.svc().select_files(id, &files, Some(&p.first()));
        if r.is_err() && finished {
            self.change_extra(id, |x| x.done = true);
        }
        self.put_id(id);
        r.map(|_| ()).map_err(|e| e.to_string())
    }

    // -------------------------------------------------------------- settings

    fn settings_now(&self) -> Settings {
        let now = self.svc().settings();
        let d = self.store.condition_defaults().unwrap_or_default();
        let target = self.default_target();
        let ui = lock(&self.ui);
        let s = ui.p.strings();
        let vm = ndm_view::SettingsInput {
            system_download_dir: target.label.clone(),
            max_jobs: now.max_concurrent_jobs,
            connections: now.default_policy.connections,
            speed_bps: now.global_bytes_per_sec,
            upload_bps: now.torrent.upload_limit_bps,
            check_site_manifest: now.checks.site_manifest,
            check_checksum_files: now.checks.checksum_files,
            compute_hashes: now.checks.compute_hashes,
            version: self.cfg.version.clone(),
            ..ndm_view::SettingsInput::default()
        }
        .view(s);
        let no_limit = s.t("automation-window-cap-placeholder");
        let field = |id: &str, label, help, text, placeholder: &str| Field {
            id: id.to_owned(),
            label,
            help,
            text,
            placeholder: placeholder.to_owned(),
        };
        let toggle = |id: &str, label: &str, on| Toggle {
            id: id.to_owned(),
            label: s.t(label),
            help: None,
            on,
        };
        Settings {
            folder: vm.folder_value,
            custom_folder: target.tree_uri.is_some(),
            fields: vec![
                field("max-jobs", vm.max_label, String::new(), vm.max_text, "4"),
                field(
                    "connections",
                    vm.connections_label,
                    String::new(),
                    vm.connections_text,
                    "8",
                ),
                field(
                    "speed",
                    vm.speed_label,
                    vm.speed_help,
                    vm.speed_text,
                    &no_limit,
                ),
            ],
            conditions: vec![
                toggle("unmetered", "add-only-unmetered", d.unmetered),
                toggle("power", "add-only-power", d.on_power),
            ],
            checks: vm
                .checks
                .into_iter()
                .map(|t| Toggle {
                    id: t.id.to_owned(),
                    label: t.label,
                    help: t.help,
                    on: t.on,
                })
                .collect(),
            upload: field(
                "upload",
                vm.upload_label,
                String::new(),
                vm.upload_text,
                &no_limit,
            ),
            port_note: vm.port_note,
            version_line: vm.about.version_line,
            licence: vm.about.licence,
        }
    }

    fn apply_setting(&self, id: &str, value: &str) -> Result<(), String> {
        let svc = self.svc();
        let mut now = svc.settings();
        let on = value == "true";
        let s = crate::strings();
        match id {
            "unmetered" | "power" => {
                let mut d: ConditionDefaults = self.store.condition_defaults().unwrap_or_default();
                if id == "power" {
                    d.on_power = on;
                } else {
                    d.unmetered = on;
                }
                return svc
                    .set_condition_defaults(d)
                    .map(|_| ())
                    .map_err(|e| e.to_string());
            }
            "max-jobs" => now.max_concurrent_jobs = ndm_view::parse_max_jobs(value, &s)?,
            "connections" => {
                now.default_policy.connections = ndm_view::parse_connections(value, &s)?;
            }
            "speed" => now.global_bytes_per_sec = ndm_view::parse_speed_mb(value, 1, &s)?,
            "upload" => {
                now.torrent.upload_limit_bps =
                    ndm_view::parse_speed_mb(value, MIN_TORRENT_BPS, &s)?
                        .map(|b| u32::try_from(b).unwrap_or(u32::MAX));
            }
            "check-site" => now.checks.site_manifest = on,
            "check-sums" => now.checks.checksum_files = on,
            "check-hash" => now.checks.compute_hashes = on,
            other => return Err(format!("no setting {other}")),
        }
        svc.set_settings(now).map(|_| ()).map_err(|e| e.to_string())
    }
}

fn source_of(url: &str, torrent: Option<&[u8]>) -> Result<Source, String> {
    match torrent {
        Some(bytes) => Source::torrent_file(bytes),
        None if url.to_ascii_lowercase().starts_with("magnet:") => Source::magnet(url),
        None => Source::http(url),
    }
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
