//! Automation in the job service (M1 item 6): the gate in front of the
//! dispatcher, the speed cap that follows the download window, watch folders
//! and the settings the Automation page edits.
//!
//! How a job waits:
//!
//! * the dispatcher asks [`ndm_automation::evaluate`] about every job that
//!   could start. `Wait` parks it in `Waiting(reason)` (the reason codes are
//!   in `ndm_types::automation`); `Go` lets it run. Parked jobs are looked at
//!   again on every tick, so they start by themselves when the condition clears;
//! * a running job whose window closes or whose condition is lost is stopped
//!   the way Pause stops it and parked in `Waiting` (progress is kept);
//! * Resume / "Start now" sets a stored override: the gate lets that job
//!   through from then on (until its automation is changed);
//! * only the automation reasons are ever lifted by the gate; `Paused`,
//!   `disk_space` and `torrent_active` are left alone.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use ndm_automation::jiff;
use ndm_automation::{
    Conditions, Env, Sample, SystemConditions, TimeZone, Verdict, WatchHost, WatchOptions,
    WatchSpec, Watchers, cap_now, evaluate, window_state,
};
use ndm_proto::{AutomationStatus, AutomationView, Settings};
use ndm_store::JobRecord;
use ndm_types::automation::{
    ConditionDefaults, JobAutomation, NewWatchFolder, NewWindow, TimeWindow, WAIT_START_AT,
    WAIT_WINDOW, WatchFolder, WindowDef, is_automation_wait, wait_time,
};
use ndm_types::{JobId, JobRequest, JobState, Source};

use super::{Inner, Intent, JobService, RunningJob, ServiceError, plock};

/// Windows are looked at this far ahead (see `ndm_automation::window`); a change
/// beyond it is "never" for the page.
const HORIZON_MS: i64 = 8 * 24 * 3_600_000;

/// What the daemon needs to run automation; tests replace the parts.
pub struct AutomationOptions {
    /// Where "metered" and "on battery" come from.
    pub conditions: Arc<dyn Conditions>,
    /// How often conditions and the clock are looked at when nothing else wakes the dispatcher.
    pub tick: Duration,
    /// The zone windows are read in; `None` = the computer's.
    pub time_zone: Option<TimeZone>,
    /// Watch-folder timings.
    pub watch: WatchOptions,
}

impl Default for AutomationOptions {
    fn default() -> Self {
        Self {
            conditions: Arc::new(SystemConditions),
            tick: Duration::from_secs(15),
            time_zone: None,
            watch: WatchOptions::default(),
        }
    }
}

/// The automation part of the service state.
pub(super) struct AutoState {
    conditions: Mutex<Arc<dyn Conditions>>,
    sample: Mutex<Sample>,
    /// False until the first reading: until then nothing is parked on a guess.
    sampled: AtomicBool,
    tz: Mutex<Option<TimeZone>>,
    tick: Mutex<Duration>,
    watch_opts: Mutex<WatchOptions>,
    watchers: Mutex<Option<Watchers>>,
    /// The caps last given to the engine (so an unchanged cap is not reapplied).
    applied: Mutex<Option<(Option<u64>, Option<u32>)>>,
}

impl AutoState {
    pub(super) fn new(o: AutomationOptions) -> Self {
        Self {
            conditions: Mutex::new(o.conditions),
            sample: Mutex::new(Sample::default()),
            sampled: AtomicBool::new(false),
            tz: Mutex::new(o.time_zone),
            tick: Mutex::new(o.tick),
            watch_opts: Mutex::new(o.watch),
            watchers: Mutex::new(None),
            applied: Mutex::new(None),
        }
    }

    pub(super) fn tick(&self) -> Duration {
        *plock(&self.tick)
    }
}

/// Everything the gate needs for one dispatch round.
pub(super) struct GateCtx {
    now: jiff::Timestamp,
    tz: TimeZone,
    windows: Vec<TimeWindow>,
    sample: Sample,
    auto: HashMap<JobId, (JobAutomation, bool)>,
}

impl GateCtx {
    pub(super) fn verdict(&self, id: JobId) -> Verdict {
        let Some((auto, overridden)) = self.auto.get(&id) else {
            return Verdict::Go;
        };
        evaluate(
            auto,
            *overridden,
            &Env {
                now: self.now,
                tz: &self.tz,
                windows: &self.windows,
                sample: self.sample,
            },
        )
    }
}

/// Seconds-and-a-bit: how soon a stopped job is looked at again is the tick.
impl JobService {
    // ------------------------------------------------------ test and wiring knobs

    /// Replace the source of "metered" / "on battery" (tests use a fake).
    pub fn set_conditions(&self, c: Arc<dyn Conditions>) {
        *plock(&self.inner.auto.conditions) = c;
    }

    /// Change the tick (takes effect after the current one).
    pub fn set_automation_tick(&self, d: Duration) {
        *plock(&self.inner.auto.tick) = d;
        self.inner.wake.notify_one();
    }

    /// Read windows in this zone instead of the computer's (`None` = the computer's).
    pub fn set_time_zone(&self, tz: Option<TimeZone>) {
        *plock(&self.inner.auto.tz) = tz;
        self.inner.wake.notify_one();
    }

    /// Change the watch-folder timings; running watchers restart with them.
    pub fn set_watch_options(&self, o: WatchOptions) {
        *plock(&self.inner.auto.watch_opts) = o;
        self.sync_watchers(true);
    }

    /// Read the conditions now, then let the dispatcher look at every job.
    pub async fn refresh_conditions(&self) {
        let c = Arc::clone(&plock(&self.inner.auto.conditions));
        let s = c.sample().await;
        *plock(&self.inner.auto.sample) = s;
        self.inner.auto.sampled.store(true, Ordering::SeqCst);
        self.inner.wake.notify_one();
    }

    // ------------------------------------------------------------- the gate

    fn time_zone(&self) -> TimeZone {
        plock(&self.inner.auto.tz)
            .clone()
            .unwrap_or_else(TimeZone::system)
    }

    pub(super) fn gate_ctx(&self) -> Result<GateCtx, ndm_store::StoreError> {
        let store = &self.inner.store;
        Ok(GateCtx {
            now: jiff::Timestamp::now(),
            tz: self.time_zone(),
            windows: store.list_windows()?.iter().map(|w| w.window).collect(),
            sample: *plock(&self.inner.auto.sample),
            auto: store.all_job_automation()?,
        })
    }

    /// Park `job` in `Waiting(reason)` (once: an unchanged reason is not rewritten).
    pub(super) fn park(&self, job: &JobRecord, reason: &str) {
        if matches!(&job.state, JobState::Waiting(r) if r == reason) {
            return;
        }
        match self
            .inner
            .store
            .set_state(job.id, &JobState::Waiting(reason.to_owned()))
        {
            Ok(()) => self.emit_changed(job.id),
            Err(e) => tracing::warn!(job = %job.id, error = %e, "could not park the job"),
        }
    }

    /// Stop running jobs that must wait now (window closed, power lost, ...).
    pub(super) fn enforce_on_running(
        &self,
        running: &HashMap<JobId, Arc<RunningJob>>,
        ctx: &GateCtx,
    ) {
        for (id, rj) in running {
            let Verdict::Wait { reason, .. } = ctx.verdict(*id) else {
                continue;
            };
            let mut intent = plock(&rj.intent);
            if *intent == Intent::None {
                *intent = Intent::Gate;
                *plock(&rj.gate_reason) = Some(reason);
                rj.cancel.cancel();
            }
        }
    }

    /// After a submit, park a job that must not start yet *before* it is announced.
    pub(super) fn park_if_gated(&self, id: JobId) {
        if !self.inner.auto.sampled.load(Ordering::SeqCst) {
            return; // The dispatcher parks it after the first reading.
        }
        let Ok(ctx) = self.gate_ctx() else { return };
        if let Verdict::Wait { reason, .. } = ctx.verdict(id)
            && let Ok(job) = self.inner.store.get_job(id)
        {
            self.park(&job, &reason);
        }
    }

    /// Give a new job the automation its request carries, or the defaults.
    pub(super) fn attach_automation(
        &self,
        id: JobId,
        auto: Option<JobAutomation>,
    ) -> Result<(), ServiceError> {
        let auto = match auto {
            Some(a) => a,
            None => self.inner.store.condition_defaults()?.to_job(),
        };
        if !auto.is_empty() {
            self.inner.store.set_job_automation(id, &auto)?;
        }
        Ok(())
    }

    /// Validate an automation from outside.
    pub(super) fn check_automation(auto: &JobAutomation) -> Result<(), ServiceError> {
        auto.validate()
            .map_err(|e| ServiceError::BadRequest(e.to_string()))
    }

    /// Replace a job's automation (`PUT /jobs/{id}/automation`). Clears any override.
    pub fn set_job_automation(
        &self,
        id: JobId,
        auto: JobAutomation,
    ) -> Result<ndm_proto::JobView, ServiceError> {
        Self::check_automation(&auto)?;
        let job = self.inner.store.get_job(id)?;
        if matches!(job.state, JobState::Done | JobState::Cancelled) {
            return Err(ServiceError::Conflict(format!(
                "job {id} is {} and cannot be scheduled",
                job.state.tag()
            )));
        }
        if auto.is_empty() {
            self.inner.store.clear_job_automation(id)?;
        } else {
            self.inner.store.set_job_automation(id, &auto)?;
        }
        self.emit_changed(id);
        self.inner.wake.notify_one();
        self.get(id)
    }

    /// "Start now": run the job regardless of its schedule and conditions.
    pub fn start_now(&self, id: JobId) -> Result<ndm_proto::JobView, ServiceError> {
        let job = self.inner.store.get_job(id)?;
        if job.state == JobState::Done {
            return Err(ServiceError::Conflict(format!("job {id} is already done")));
        }
        self.inner.store.set_job_override(id, true)?;
        self.resume(id)
    }

    // ------------------------------------------------------- caps and windows

    /// The next `apply_caps` gives the engine everything again.
    pub(super) fn forget_applied_caps(&self) {
        *plock(&self.inner.auto.applied) = None;
    }

    /// What the engine is limited to right now: the global download cap and the
    /// torrent session limits (settings and open windows combined).
    pub fn limits_in_force(&self) -> (Option<u64>, ndm_torrent::Limits) {
        (
            self.inner.engine.global_bytes_per_sec(),
            self.inner.engine.torrent_limits(),
        )
    }

    /// Give the engine the speed caps that apply now: the user's global cap,
    /// lowered by the cap of any open window. Torrents get the same download cap.
    pub(super) fn apply_caps(&self, settings: &Settings) {
        let caps: Vec<(TimeWindow, Option<u64>)> = self
            .inner
            .store
            .list_windows()
            .map(|w| w.iter().map(|d| (d.window, d.cap_bps)).collect())
            .unwrap_or_default();
        let window_cap = cap_now(&caps, &self.time_zone(), jiff::Timestamp::now());
        let global = min_opt(settings.global_bytes_per_sec, window_cap);
        let torrent_down = min_opt(
            settings.torrent.download_limit_bps.map(u64::from),
            window_cap,
        )
        .map(|b| u32::try_from(b).unwrap_or(u32::MAX).max(16_384));
        let mut applied = plock(&self.inner.auto.applied);
        if *applied == Some((global, torrent_down)) {
            return;
        }
        *applied = Some((global, torrent_down));
        drop(applied);
        self.inner.engine.set_global_bytes_per_sec(global);
        let mut s = settings.clone();
        s.torrent.download_limit_bps = torrent_down;
        super::apply_torrent_settings(&self.inner.engine, &s);
    }

    /// What the Automation page shows.
    pub fn automation(&self) -> Result<AutomationView, ServiceError> {
        let store = &self.inner.store;
        let windows = store.list_windows()?;
        let tz = self.time_zone();
        let now = jiff::Timestamp::now();
        let spans: Vec<TimeWindow> = windows.iter().map(|w| w.window).collect();
        let caps: Vec<_> = windows.iter().map(|w| (w.window, w.cap_bps)).collect();
        let st = (!spans.is_empty()).then(|| window_state(&spans, &tz, now));
        let sample = *plock(&self.inner.auto.sample);
        Ok(AutomationView {
            defaults: store.condition_defaults()?,
            watch: store.list_watch_folders()?,
            status: AutomationStatus {
                time_zone: tz.iana_name().unwrap_or("UTC").to_owned(),
                window_open: st.map(|s| s.is_open()),
                // A window that never closes (or opens) within the horizon has no "next change".
                window_changes_at_ms: st
                    .and_then(|s| s.next_change())
                    .filter(|t| t.as_millisecond() < now.as_millisecond() + HORIZON_MS)
                    .map(jiff::Timestamp::as_millisecond),
                cap_bps: cap_now(&caps, &tz, now),
                metered: sample.metered,
                on_battery: sample.on_battery,
                battery_percent: sample.battery_percent,
            },
            windows,
        })
    }

    /// Add a download window.
    pub fn add_window(&self, w: NewWindow) -> Result<WindowDef, ServiceError> {
        w.window
            .validate()
            .map_err(|e| ServiceError::BadRequest(e.to_string()))?;
        if w.cap_bps == Some(0) {
            return Err(ServiceError::BadRequest(
                "a speed cap must be positive (leave it out for no cap)".into(),
            ));
        }
        let def = self.inner.store.add_window(&w)?;
        self.windows_changed();
        self.automation_changed();
        Ok(def)
    }

    /// Remove a download window.
    pub fn remove_window(&self, id: i64) -> Result<(), ServiceError> {
        if !self.inner.store.delete_window(id)? {
            return Err(ServiceError::NotFound(format!("no window {id}")));
        }
        self.windows_changed();
        self.automation_changed();
        Ok(())
    }

    /// Tell every client to read `GET /automation` again.
    fn automation_changed(&self) {
        self.inner.bus.publish(ndm_proto::Event::AutomationChanged);
    }

    fn windows_changed(&self) {
        self.apply_caps(&self.settings());
        self.inner.wake.notify_one();
    }

    /// Replace the conditions new downloads get.
    pub fn set_condition_defaults(
        &self,
        d: ConditionDefaults,
    ) -> Result<ConditionDefaults, ServiceError> {
        self.inner.store.set_condition_defaults(&d)?;
        self.automation_changed();
        Ok(d)
    }

    // ---------------------------------------------------------- watch folders

    /// Watch a folder (it is scanned at once).
    pub fn add_watch_folder(&self, w: NewWatchFolder) -> Result<WatchFolder, ServiceError> {
        let bad = |m: String| Err(ServiceError::BadRequest(m));
        let path = PathBuf::from(w.path.trim());
        if !path.is_absolute() {
            return bad(format!("{} is not an absolute folder path", path.display()));
        }
        if !path.is_dir() {
            return bad(format!("{} is not a folder that exists", path.display()));
        }
        if let Some(d) = &w.dest
            && !Path::new(d).is_absolute()
        {
            return bad(format!("the download folder {d} must be an absolute path"));
        }
        if let Some(d) = &w.done_dir {
            let p = Path::new(d.trim());
            if !p.is_absolute()
                && p.components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return bad(
                    "the folder for processed files may not climb out of the watched folder".into(),
                );
            }
            // Moving a file into the folder it came from would never end.
            let lexical: PathBuf = path
                .join(p)
                .components()
                .filter(|c| !matches!(c, std::path::Component::CurDir))
                .collect();
            if !d.trim().is_empty() && lexical == path {
                return bad(
                    "processed files need a folder of their own, not the watched folder itself"
                        .into(),
                );
            }
        }
        let new = NewWatchFolder {
            path: path.to_string_lossy().into_owned(),
            dest: w.dest.filter(|d| !d.trim().is_empty()),
            done_dir: w.done_dir.filter(|d| !d.trim().is_empty()),
        };
        let Some(folder) = self.inner.store.add_watch_folder(&new)? else {
            return Err(ServiceError::Conflict(format!(
                "{} is already watched",
                path.display()
            )));
        };
        self.sync_watchers(false);
        self.automation_changed();
        Ok(folder)
    }

    /// Stop watching a folder (files already moved stay where they are).
    pub fn remove_watch_folder(&self, id: i64) -> Result<(), ServiceError> {
        if !self.inner.store.delete_watch_folder(id)? {
            return Err(ServiceError::NotFound(format!("no watch folder {id}")));
        }
        self.sync_watchers(false);
        self.automation_changed();
        Ok(())
    }

    /// Make the running watchers match the stored folders. `restart` rebuilds them
    /// (new timings).
    pub(super) fn sync_watchers(&self, restart: bool) {
        let folders = match self.inner.store.list_watch_folders() {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(error = %e, "cannot read the watch folders");
                return;
            }
        };
        let specs: Vec<WatchSpec> = folders
            .iter()
            .map(|f| {
                WatchSpec::new(
                    f.id,
                    PathBuf::from(&f.path),
                    f.dest.as_ref().map(PathBuf::from),
                    f.done_dir.as_deref(),
                )
            })
            .collect();
        let mut slot = plock(&self.inner.auto.watchers);
        if restart || slot.is_none() {
            let host: Arc<dyn WatchHost> = Arc::new(ServiceHost(Arc::downgrade(&self.inner)));
            *slot = Some(Watchers::new(
                host,
                plock(&self.inner.auto.watch_opts).clone(),
            ));
        }
        if let Some(w) = slot.as_ref() {
            w.set_folders(specs);
        }
    }

    pub(super) fn stop_watchers(&self) {
        if let Some(w) = plock(&self.inner.auto.watchers).take() {
            w.stop();
        }
    }

    /// A job request for `source` into `dest`, or the default download folder.
    fn watch_request(&self, source: Source, dest: Option<&Path>) -> Result<JobRequest, String> {
        let dir = dest
            .map(Path::to_path_buf)
            .or_else(|| self.settings().default_download_dir.map(PathBuf::from))
            .or_else(|| {
                directories::UserDirs::new().and_then(|d| d.download_dir().map(Path::to_path_buf))
            })
            .ok_or("no download folder is set (see Settings)")?;
        Ok(JobRequest::to_dir(source, dir))
    }
}

fn min_opt(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The watch folders' view of the service. Holds the service weakly: the
/// service owns the watchers, so a strong reference would be a cycle.
struct ServiceHost(Weak<Inner>);

impl ServiceHost {
    fn service(&self) -> Option<JobService> {
        self.0.upgrade().map(|inner| JobService { inner })
    }
}

#[async_trait]
impl WatchHost for ServiceHost {
    async fn seen(&self, sha256: &str) -> bool {
        self.service()
            .is_some_and(|s| s.inner.store.ledger_seen(sha256).unwrap_or(false))
    }

    async fn submit(&self, source: Source, dest: Option<&Path>) -> Result<(), String> {
        let svc = self.service().ok_or("the daemon is stopping")?;
        let request = svc.watch_request(source, dest)?;
        svc.submit_with(request, false, None)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn record(&self, sha256: &str, file: &Path, outcome: &str) {
        if let Some(s) = self.service()
            && let Err(e) = s
                .inner
                .store
                .ledger_record(sha256, &file.to_string_lossy(), outcome)
        {
            tracing::warn!(error = %e, "could not record the processed file");
        }
    }
}

/// The time a waiting job is next worth looking at, from its reason.
pub(super) fn next_start_of(state: &JobState) -> Option<i64> {
    match state {
        JobState::Waiting(r) => wait_time(r, WAIT_START_AT).or_else(|| wait_time(r, WAIT_WINDOW)),
        _ => None,
    }
}

/// True for a job the gate may start by itself.
pub(super) fn gate_owned(state: &JobState) -> bool {
    matches!(state, JobState::Waiting(r) if is_automation_wait(r))
}
