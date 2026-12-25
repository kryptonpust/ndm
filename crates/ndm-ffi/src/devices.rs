//! The person's other devices (`docs/mesh.md`): the mesh in the app's process, and the Devices
//! screen. The mesh runs only while [`Core::set_present`] says so: while the app is open, a
//! transfer runs or the phone is kept available to the others. It has no keys and opens no
//! socket until a device is paired.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::stream::BoxStream;
use ndm_mesh::{
    DeviceId, EventFrame, FinishedFile, Host as MeshHost, KeySeal, Mesh, MeshConfig, MeshError,
    MeshNet, Refusal, RefusalCode, RemoteJob,
};
use ndm_proto::{
    Capabilities, DeviceJobs, DeviceList, Event, JobAction, JobList, JobView, JoinDevices,
    PairingView, Role as MeshRole, StartPairing, SubmitResponse, UpdateDevice,
};
use ndm_types::{JobId, JobRequest};
use tokio::sync::Notify;

use crate::app::{Core, ctx, lock};
use crate::records::*;

const PLACE_KEY: &str = "android.place";
/// How often the other devices are asked how they are while someone looks.
const ASK: Duration = Duration::from_secs(15);
/// How long until a device's downloads are asked for again, after they could not be followed.
const AGAIN: Duration = Duration::from_secs(3);
/// The start of a pairing code.
const CODE: &str = "ndm-pair-1:";
/// Id of "All my devices" in "Download on".
pub(crate) const ALL_DEVICES: &str = "*";

/// An unknown connection counts as one that costs money: it is a phone.
const UNKNOWN_IS_METERED: bool = true;

/// The phone's state as the helping side of a download sees it.
fn power_of(c: crate::publish::Conditions) -> ndm_together::Power {
    ndm_together::Power {
        metered: c.metered.unwrap_or(UNKNOWN_IS_METERED),
        low_battery: ndm_proto::low_battery(c.on_battery, c.battery_percent),
    }
}

/// The same state, as the Devices screen explains it.
fn help_state(c: crate::publish::Conditions) -> ndm_view::HelpState {
    ndm_view::HelpState {
        metered: c.metered,
        unknown_is_metered: UNKNOWN_IS_METERED,
        on_battery: c.on_battery,
        battery_percent: c.battery_percent,
    }
}

/// What is known about the others right now.
#[derive(Default)]
pub(crate) struct State {
    /// Name of this phone, for its first pairing.
    pub(crate) name: String,
    list: DeviceList,
    /// From the last time each was asked.
    capabilities: HashMap<String, Capabilities>,
    asked: Option<Instant>,
    /// Someone looks at the Devices screen.
    watching: bool,
    /// The downloads screen is there, to list the others' downloads.
    listing: bool,
    jobs: BTreeMap<String, DeviceJobs>,
    followers: HashMap<String, tokio::task::JoinHandle<()>>,
    sent: Option<Devices>,
}

impl State {
    /// Whether the others' downloads are followed. The downloads screen alone asks for
    /// nothing while nobody is connected to this phone.
    fn follows(&self, linked: bool) -> bool {
        self.watching || (self.listing && linked)
    }

    /// Nobody looks any more: stop following. What was listed would grow old and still look
    /// as if it ran, so it goes too.
    fn unwatched(&mut self) {
        if !self.watching && !self.listing {
            self.followers.drain().for_each(|(_, t)| t.abort());
            self.jobs.clear();
        }
    }
}

/// Another device is in this phone's group.
fn is_linked(mesh: &Mesh) -> bool {
    !mesh.is_removed() && !mesh.members().is_empty()
}

/// The rows of `downloads` that the downloads screen lists under `filter` while `query` is
/// searched for: the unfinished ones, under "All downloads" and "Downloading", with every word
/// of the query in the name.
#[uniffi::export]
pub fn others_in_list(downloads: Vec<RemoteRow>, filter: Filter, query: &str) -> Vec<RemoteRow> {
    if !matches!(filter, Filter::All | Filter::Downloading) {
        return Vec::new();
    }
    let query = query.to_lowercase();
    downloads
        .into_iter()
        .filter(|r| {
            let name = r.name.to_lowercase();
            r.unfinished && query.split_whitespace().all(|w| name.contains(w))
        })
        .collect()
}

/// An error of the mesh in words for a phone: without the hints for the command line.
pub(crate) fn mesh_words(e: &MeshError) -> String {
    match e {
        MeshError::Removed => crate::text("devices-removed"),
        MeshError::NoGroup => crate::text("devices-none-yet"),
        e => words(&e.to_string()),
    }
}

pub(crate) fn words(reason: &str) -> String {
    let plain = match reason.find('`') {
        Some(at) => reason[..at].trim_end_matches([' ', '(', ';', ',', ':', '.']),
        None => reason,
    };
    let mut c = plain.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

impl From<MeshRole> for Role {
    fn from(r: MeshRole) -> Self {
        match r {
            MeshRole::Admin => Role::Admin,
            MeshRole::Member => Role::Member,
            MeshRole::ReceiveOnly => Role::ReceiveOnly,
        }
    }
}

impl From<Role> for MeshRole {
    fn from(r: Role) -> Self {
        match r {
            Role::Admin => MeshRole::Admin,
            Role::Member => MeshRole::Member,
            Role::ReceiveOnly => MeshRole::ReceiveOnly,
        }
    }
}

/// The device's key file, encrypted with a key that stays in the Android Keystore.
struct Keystore(Arc<dyn crate::Host>);

impl KeySeal for Keystore {
    fn seal(&self, plain: &[u8]) -> std::io::Result<Vec<u8>> {
        self.0
            .seal_keys(plain.to_vec())
            .map_err(std::io::Error::other)
    }

    fn open(&self, sealed: &[u8]) -> std::io::Result<Vec<u8>> {
        self.0
            .open_keys(sealed.to_vec())
            .map_err(std::io::Error::other)
    }
}

/// The app as the download manager behind the mesh. It survives a restart of the job
/// service, and knows where finished files went.
struct Phone(Weak<Core>);

impl Phone {
    fn core(&self) -> Result<Arc<Core>, Refusal> {
        self.0
            .upgrade()
            .ok_or_else(|| Refusal::new(RefusalCode::Internal, "NDM is closing"))
    }
}

#[async_trait]
impl MeshHost for Phone {
    async fn capabilities(&self) -> Capabilities {
        match self.core() {
            Ok(c) => MeshHost::capabilities(&c.svc()).await,
            Err(_) => Capabilities::default(),
        }
    }

    fn download_folder(&self) -> Option<PathBuf> {
        self.0.upgrade().map(|c| c.root().to_path_buf())
    }

    async fn submit(&self, request: JobRequest, force: bool) -> Result<SubmitResponse, Refusal> {
        let c = self.core()?;
        c.run_again().await;
        // As for a download added here: it is published where the person's downloads go.
        let _adding = c.adding.lock().await;
        let r = MeshHost::submit(&c.svc(), request, force).await?;
        if r.created {
            let target = c.default_target();
            c.change_extra(r.job.id, |x| x.target = target);
            c.put_id(r.job.id);
        }
        Ok(r)
    }

    async fn jobs(&self) -> Result<JobList, Refusal> {
        MeshHost::jobs(&self.core()?.svc()).await
    }

    async fn job(&self, id: JobId) -> Result<JobView, Refusal> {
        MeshHost::job(&self.core()?.svc(), id).await
    }

    async fn control(&self, id: JobId, action: JobAction) -> Result<JobView, Refusal> {
        let c = self.core()?;
        if action == JobAction::Resume {
            c.run_again().await;
        }
        MeshHost::control(&c.svc(), id, action).await
    }

    fn events(&self, since: Option<(String, u64)>) -> BoxStream<'static, EventFrame> {
        match self.core() {
            Ok(c) => MeshHost::events(&c.svc(), since),
            Err(_) => Box::pin(futures::stream::empty()),
        }
    }

    async fn finished_file(&self, id: JobId) -> Result<FinishedFile, Refusal> {
        let c = self.core()?;
        let f = MeshHost::finished_file(&c.svc(), id).await?;
        let x = c.extra(&id.to_string());
        if !x.done {
            return Ok(f);
        }
        let not = |m: &str| Refusal::new(RefusalCode::Conflict, m);
        let [one] = x.files.as_slice() else {
            return Err(not("only single files can be copied so far"));
        };
        let (host, uri) = (Arc::clone(&c.host), one.uri.clone());
        let path = tokio::task::spawn_blocking(move || host.published_path(uri))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| {
                not("this phone keeps the file in a folder other devices cannot read from")
            })?;
        let modified = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .ok_or_else(|| not("the file is no longer where it was saved"))?;
        Ok(published(f, path.into(), one.size, modified))
    }
}

/// The published copy of a finished file. Publishing gives it a new date, so the receipt's
/// finishing date would refuse every copy, and the date it has says nothing about later
/// changes. The receipt's checksum does: the device that fetches throws away a file that
/// does not have it. Without one, a change that keeps the size is not noticed.
fn published(f: FinishedFile, path: PathBuf, size: u64, modified: Duration) -> FinishedFile {
    FinishedFile {
        path,
        size,
        blake3: f.blake3,
        finished_at_ms: i64::try_from(modified.as_millis()).unwrap_or(i64::MAX),
    }
}

/// Keeps the screen up to date for as long as the core lives.
pub(crate) async fn worker(core: Weak<Core>, wake: Arc<Notify>) {
    let mut seen = 0;
    let mut had_others = false;
    loop {
        let Some(c) = core.upgrade() else { return };
        let mesh = c.mesh();
        let linked = mesh.as_ref().is_some_and(is_linked);
        let (watching, follows, stale) = {
            let d = lock(&c.devices);
            let stale = d.asked.is_none_or(|t| t.elapsed() >= ASK);
            (d.watching, d.follows(linked), stale)
        };
        let mut changes = mesh.as_ref().map(Mesh::subscribe);
        if let Some(m) = &mesh {
            let now = changes.as_ref().map_or(0, |r| *r.borrow());
            let news = std::mem::replace(&mut seen, now) != now;
            // Only the Devices screen says how each device is: asking calls the ones that
            // are off too.
            let (look, probe) = ((follows && stale) || news, (watching && stale) || news);
            c.look_at_devices(m, look, probe).await;
        }
        c.send_devices();
        // Whether a download's menu offers other devices changes with the group.
        let others = c.has_other_devices();
        if std::mem::replace(&mut had_others, others) != others {
            c.dirty.notify_one();
        }
        // A pairing counts seconds and is not announced; jobs of others come in between.
        let quick = mesh
            .as_ref()
            .is_some_and(|m| follows || m.pairing().is_some());
        drop((c, mesh));
        let pause = if quick { 500 } else { 10_000 };
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(pause)) => {}
            () = wake.notified() => {}
            () = async { match changes.as_mut() {
                Some(r) if !quick => { let _ = r.changed().await; }
                _ => std::future::pending().await,
            } } => {}
        }
    }
}

impl Core {
    pub(crate) fn mesh(&self) -> Option<Mesh> {
        lock(&self.mesh).clone()
    }

    /// Downloads with all devices, and help for theirs.
    fn start_together(&self, mesh: &Mesh) -> ndm_together::Together {
        let mut cfg = ndm_together::Config::new(self.data_dir().join("together"));
        // Less than a computer: every piece held is up to 8 MiB.
        cfg.max_helping = 1;
        cfg.max_held = 6;
        cfg.torrent = Some(if self.cfg.closed_world {
            ndm_together::TorrentConfig::local("")
        } else {
            ndm_together::TorrentConfig::new("")
        });
        let host = Arc::clone(&self.host);
        let power = move || power_of(host.conditions());
        ndm_together::Together::start(&self.engine, mesh, cfg, Arc::new(power))
    }

    fn identity_file(&self) -> PathBuf {
        self.data_dir().join("mesh-identity.json")
    }

    /// Take the list as it is known and follow who is to be followed. `look`: this counts as
    /// the look that is due. `probe`: also ask each device how it is.
    async fn look_at_devices(&self, mesh: &Mesh, look: bool, probe: bool) {
        let list = match mesh.list(false).await {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!("devices: {e}");
                return;
            }
        };
        let others: Vec<String> = list
            .devices
            .iter()
            .filter(|d| !d.this)
            .map(|d| d.id.clone())
            .collect();
        let linked = is_linked(mesh);
        let start = {
            let mut d = lock(&self.devices);
            d.list = list;
            d.jobs.retain(|id, _| others.contains(id));
            let follows = d.follows(linked);
            d.followers.retain(|id, t| {
                let keep = follows && others.contains(id) && !t.is_finished();
                if !keep {
                    t.abort();
                }
                keep
            });
            if look {
                d.asked = Some(Instant::now());
            }
            follows && !d.list.removed
        };
        if start {
            for id in &others {
                let mut d = lock(&self.devices);
                if d.follows(linked) && !d.followers.contains_key(id) {
                    let t = self.spawn(follow(self.weak(), mesh.clone(), id.clone()));
                    d.followers.insert(id.clone(), t);
                }
            }
        }
        if probe && !others.is_empty() {
            // Takes seconds when a device is off: not here.
            let (me, mesh) = (self.weak(), mesh.clone());
            self.spawn(async move {
                let Ok(list) = mesh.list(true).await else {
                    return;
                };
                if let Some(c) = me.upgrade() {
                    let mut d = lock(&c.devices);
                    for v in &list.devices {
                        match &v.capabilities {
                            Some(k) => d.capabilities.insert(v.id.clone(), k.clone()),
                            None => d.capabilities.remove(&v.id),
                        };
                    }
                    d.list = list;
                    drop(d);
                    c.device_wake.notify_one();
                }
            });
        }
    }

    /// The page as it is now.
    pub(crate) fn devices_now(&self) -> Devices {
        let s = crate::shared_strings();
        let ctx = ctx();
        let mesh = self.mesh();
        let pairing = mesh.as_ref().and_then(Mesh::pairing);
        // The phone is read only while someone looks, and outside the lock.
        let watching = lock(&self.devices).watching;
        let now = watching.then(|| self.host.conditions());
        // Keys that are there (or should be) but cannot be used: never replaced silently.
        let locked = mesh.as_ref().is_some_and(|m| m.this_device().is_none())
            && (self.identity_file().exists() || !lock(&self.devices).list.devices.is_empty());
        let linked = mesh.as_ref().filter(|_| !locked).map(is_linked);
        let d = lock(&self.devices);
        let mut list = d.list.clone();
        for v in &mut list.devices {
            if v.capabilities.is_none() {
                v.capabilities = d.capabilities.get(&v.id).cloned();
            }
        }
        let vm = ndm_view::devices_vm(&list, s, &ctx);
        let mut jobs: Vec<DeviceJobs> = d.jobs.values().cloned().collect();
        // Renamed since it was asked for its downloads.
        for j in &mut jobs {
            if let Some(v) = list.devices.iter().find(|v| v.id == j.device) {
                j.name.clone_from(&v.name);
            }
        }
        drop(d);
        // A device that is not there runs nothing, whatever it said last.
        let there: Vec<&str> = list
            .devices
            .iter()
            .filter(|v| linked == Some(true) && v.online)
            .map(|v| v.id.as_str())
            .collect();
        let downloads = ndm_view::remote_rows(&jobs, s, &ctx)
            .into_iter()
            .map(|r| {
                let copy = self.copy_of(&r.device, &r.key);
                RemoteRow {
                    copying: copy == Some(false),
                    copied: copy == Some(true),
                    key: r.key,
                    name: r.name,
                    kind: r.kind.into(),
                    detail: r.detail,
                    percent: r.percent,
                    fill: r.fill,
                    pause: r.pause,
                    moving: r.moving,
                    unfinished: r.unfinished && there.contains(&r.device.as_str()),
                    device: r.device,
                    can_copy: r.can_copy,
                }
            })
            .collect();
        let own = self.mesh().map_or_else(Default::default, |m| m.settings());
        Devices {
            linked,
            trouble: locked.then(|| s.t("devices-keys-lost")),
            paired: vm.paired,
            removed: vm.removed,
            can_manage: vm.can_manage,
            devices: vm
                .devices
                .into_iter()
                .map(|v| Device {
                    id: v.id,
                    name: v.name,
                    this: v.this,
                    online: v.online,
                    status: v.status,
                    role: v.role_value.into(),
                    role_label: v.role,
                    phone: v.phone,
                    takes_downloads: v.takes_downloads,
                })
                .collect(),
            pairing: pairing.map(pair),
            downloads,
            accept: own.accept_jobs,
            help: own.help,
            help_line: ndm_view::help_line(s),
            help_notes: now.map_or_else(Vec::new, |c| ndm_view::help_notes(&own, help_state(c), s)),
        }
    }

    fn send_devices(&self) {
        let now = self.devices_now();
        {
            let mut d = lock(&self.devices);
            if d.sent.as_ref() == Some(&now) {
                return;
            }
            d.sent = Some(now.clone());
        }
        self.listener.on_devices(now);
    }

    /// Another device is paired with this one, there or not.
    pub(crate) fn has_other_devices(&self) -> bool {
        self.mesh().as_ref().is_some_and(is_linked)
    }

    /// Where a new download can run: this phone first. Empty while no device is paired.
    pub(crate) fn places(&self, offer_all: bool) -> Vec<Place> {
        let now = self.devices_now();
        if !now.paired || now.removed || now.devices.len() < 2 {
            return Vec::new();
        }
        let s = crate::shared_strings();
        let mut v = vec![Place {
            id: None,
            all: false,
            name: s.t("add-device-this"),
            status: String::new(),
            phone: true,
            available: true,
        }];
        if offer_all {
            v.push(Place {
                id: Some(ALL_DEVICES.into()),
                all: true,
                name: s.t("add-device-all"),
                status: String::new(),
                phone: false,
                available: true,
            });
        }
        v.extend(now.devices.into_iter().filter(|d| !d.this).map(|d| Place {
            id: Some(d.id),
            all: false,
            name: d.name,
            status: d.status,
            phone: d.phone,
            available: d.takes_downloads,
        }));
        v
    }

    /// The device chosen last time, if any.
    pub(crate) fn last_place(&self) -> Option<String> {
        self.store
            .get_setting(PLACE_KEY)
            .ok()
            .flatten()
            .filter(|p| !p.is_empty())
    }

    pub(crate) fn remember_place(&self, device: Option<&str>) {
        if let Err(e) = self
            .store
            .set_setting(PLACE_KEY, device.unwrap_or_default())
        {
            tracing::warn!("could not remember the device: {e}");
        }
    }

    /// Start a download on another device; answers with what to say.
    pub(crate) async fn submit_to(
        &self,
        device: &str,
        request: JobRequest,
    ) -> Result<String, String> {
        let (mesh, id) = self.other(device)?;
        let job = RemoteJob::from_request(&request, false).map_err(|e| mesh_words(&e))?;
        mesh.submit(id, job).await.map_err(|e| mesh_words(&e))?;
        let name = lock(&self.devices)
            .list
            .devices
            .iter()
            .find(|d| d.id == device)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        Ok(crate::text_with(
            "add-device-sent",
            [("name".to_owned(), name)].into(),
        ))
    }

    fn other(&self, device: &str) -> Result<(Mesh, DeviceId), String> {
        let mesh = self.mesh().ok_or_else(|| crate::text("devices-none-yet"))?;
        let id = device.parse().map_err(|e: MeshError| mesh_words(&e))?;
        Ok((mesh, id))
    }

    /// Run something on the mesh and show what came of it.
    async fn manage<T, F>(&self, f: impl FnOnce(Mesh) -> F + Send + 'static) -> Option<String>
    where
        F: Future<Output = Result<T, MeshError>> + Send + 'static,
        T: 'static,
    {
        self.on_rt(move |c| async move {
            let Some(mesh) = c.mesh() else {
                return Some(crate::text("devices-none-yet"));
            };
            let r = f(mesh).await.map(|_| ());
            c.device_wake.notify_one();
            r.err().map(|e| mesh_words(&e))
        })
        .await
        .flatten()
    }
}

/// Follow the downloads of one device: a list, then its changes.
async fn follow(core: Weak<Core>, mesh: Mesh, id: String) {
    let Ok(device) = id.parse::<DeviceId>() else {
        return;
    };
    loop {
        let list = mesh.jobs(device).await;
        let Some(c) = core.upgrade() else { return };
        let name = mesh
            .members()
            .iter()
            .find(|d| d.id() == device)
            .map(|d| d.name.clone())
            .unwrap_or_default();
        let mut view = DeviceJobs {
            device: id.clone(),
            name,
            this: false,
            error: None,
            jobs: Vec::new(),
        };
        let since = match list {
            Ok(l) => {
                view.jobs = l.jobs;
                Some((l.epoch, l.seq))
            }
            Err(e) => {
                view.error = Some(mesh_words(&e));
                None
            }
        };
        {
            let mut d = lock(&c.devices);
            // Stopped while the list was on its way.
            if !d.watching && !d.listing {
                return;
            }
            d.jobs.insert(id.clone(), view);
        }
        drop(c);
        let answered = since.is_some();
        if answered && let Ok(mut events) = mesh.job_events(device, since).await {
            while let Ok(Some(frame)) = events.next().await {
                match frame {
                    EventFrame::Event { event } => {
                        let Some(c) = core.upgrade() else { return };
                        if let Some(d) = lock(&c.devices).jobs.get_mut(&id) {
                            apply(&mut d.jobs, event.event);
                        }
                    }
                    EventFrame::Resync { .. } => break,
                    EventFrame::Start { .. } | EventFrame::Ping => {}
                }
            }
        }
        // A device that did not answer is tried less often while only the downloads screen is
        // there: calling one that is off costs battery.
        let watching = core.upgrade().is_some_and(|c| lock(&c.devices).watching);
        let soon = watching || answered;
        tokio::time::sleep(if soon { AGAIN } else { ASK }).await;
    }
}

fn apply(jobs: &mut Vec<JobView>, e: Event) {
    match e {
        Event::JobAdded { job } | Event::JobChanged { job } => {
            match jobs.iter_mut().find(|j| j.id == job.id) {
                Some(j) => *j = job,
                None => jobs.insert(0, job),
            }
        }
        Event::JobProgress { progress } => {
            if let Some(j) = jobs.iter_mut().find(|j| j.id == progress.job_id) {
                j.progress = progress;
            }
        }
        Event::JobRemoved { id } => jobs.retain(|j| j.id != id),
        _ => {}
    }
}

/// Whether a pairing has come to its end.
pub(crate) fn pairing_over(p: PairingView) -> bool {
    pair(p).over
}

fn pair(mut p: PairingView) -> Pairing {
    p.error = p.error.map(|e| words(&e));
    let vm = ndm_view::pair_vm(&p, crate::shared_strings(), ndm_store::now_ms());
    Pairing {
        title: vm.title,
        text: vm.text,
        code: vm.code,
        seconds_left: vm.seconds_left,
        digits: vm.digits,
        asks: vm.asks,
        over: vm.over,
        failed: vm.failed,
        offering: p.offering,
    }
}

/// Whether scanned or pasted text is a pairing code.
#[uniffi::export]
pub fn is_pairing_code(text: &str) -> bool {
    text.trim().starts_with(CODE)
}

#[uniffi::export]
impl Core {
    /// The app is open, a transfer runs or the phone is kept available (`true`), or none of
    /// these. The mesh lives as long; without a paired device it does nothing.
    pub async fn set_present(&self, present: bool, device_name: String) {
        self.on_rt(move |c| async move {
            let _one = c.mesh_switch.lock().await;
            lock(&c.devices).name = device_name;
            if !present {
                // First the others lose this phone's help, then the connections close.
                let together = lock(&c.together).take();
                if let Some(t) = together {
                    t.shutdown().await;
                }
                let mesh = lock(&c.mesh).take();
                if let Some(m) = mesh {
                    m.shutdown().await;
                    let mut d = lock(&c.devices);
                    d.followers.drain().for_each(|(_, t)| t.abort());
                    d.jobs.clear();
                    d.capabilities.clear();
                    d.asked = None;
                }
            } else if c.mesh().is_none() {
                let net = if c.closed_world() {
                    MeshNet::Loopback
                } else {
                    MeshNet::Lan
                };
                let file = c.identity_file();
                let mut cfg = MeshConfig::new(net, file);
                cfg.seal = Some(Arc::new(Keystore(Arc::clone(&c.host))));
                let mesh = Mesh::start(cfg, c.store.clone(), Arc::new(Phone(c.weak())));
                *lock(&c.together) = Some(c.start_together(&mesh));
                *lock(&c.mesh) = Some(mesh);
            }
            c.device_wake.notify_one();
            c.copy_wake.notify_one();
        })
        .await;
    }

    /// The Devices screen, or the add sheet, is open: ask the others how they are and, for
    /// the screen, follow their downloads.
    pub fn watch_devices(&self, on: bool) {
        {
            let mut d = lock(&self.devices);
            // At once, also if they were asked a moment ago.
            if on && !d.watching {
                d.asked = None;
                // One that waits to try a device again tries now.
                d.followers.drain().for_each(|(_, t)| t.abort());
            }
            d.watching = on;
            d.unwatched();
        }
        self.device_wake.notify_one();
    }

    /// The downloads screen is there: while a device is linked, follow the others' downloads
    /// for it (see [`others_in_list`]).
    pub fn watch_others(&self, on: bool) {
        {
            let mut d = lock(&self.devices);
            if on && !d.listing {
                d.asked = None;
            }
            d.listing = on;
            d.unwatched();
        }
        self.device_wake.notify_one();
    }

    /// Ask once how the others are (for "Download on").
    pub fn ask_devices(&self) {
        let me = self.arc();
        self.spawn(async move {
            if let Some(m) = me.mesh() {
                me.look_at_devices(&m, true, true).await;
            }
        });
    }

    /// Show a code that lets one device in. The error is in words.
    pub async fn start_pairing(&self) -> Option<String> {
        let name = lock(&self.devices).name.clone();
        self.manage(move |m| async move {
            m.start_pairing(StartPairing {
                role: None,
                name: Some(name),
            })
            .await
        })
        .await
    }

    /// Join the devices of the one that shows `code`.
    pub async fn join_devices(&self, code: String) -> Option<String> {
        let name = lock(&self.devices).name.clone();
        self.manage(move |m| async move {
            m.join(JoinDevices {
                code: code.split_whitespace().collect(),
                name: Some(name),
            })
            .await
        })
        .await
    }

    /// The person's verdict on the digits.
    pub async fn answer_pairing(&self, same: bool) -> Option<String> {
        self.manage(move |m| async move { m.answer_pairing(same) })
            .await
    }

    /// Close the pairing dialog; a code that is still shown stops working.
    pub async fn stop_pairing(&self) {
        self.manage(|m| async move {
            m.stop_pairing().await;
            Ok(())
        })
        .await;
    }

    pub async fn rename_device(&self, id: String, name: String) -> Option<String> {
        self.manage(move |m| async move {
            m.update(
                id.parse()?,
                &UpdateDevice {
                    name: Some(name),
                    role: None,
                },
            )
        })
        .await
    }

    pub async fn set_device_role(&self, id: String, role: Role) -> Option<String> {
        self.manage(move |m| async move {
            m.update(
                id.parse()?,
                &UpdateDevice {
                    name: None,
                    role: Some(role.into()),
                },
            )
        })
        .await
    }

    pub async fn remove_device(&self, id: String) -> Option<String> {
        self.manage(move |m| async move { m.remove(id.parse()?).await })
            .await
    }

    /// Forget the group and this phone's keys.
    pub async fn leave_devices(&self) -> Option<String> {
        self.remember_place(None);
        self.manage(|m| async move { m.leave().await }).await
    }

    /// "Let my devices start downloads here".
    pub async fn accept_downloads(&self, on: bool) -> Option<String> {
        self.manage(move |m| async move {
            let mut s = m.settings();
            s.accept_jobs = on;
            m.set_settings(s).await
        })
        .await
    }

    /// Help the others with their downloads, or not.
    pub async fn help_devices(&self, on: bool) -> Option<String> {
        self.manage(move |m| async move {
            let mut s = m.settings();
            s.help = on;
            m.set_settings(s).await
        })
        .await
    }

    /// Pause or resume a download on another device.
    pub async fn control_remote(&self, device: String, key: String, pause: bool) -> Option<String> {
        let action = if pause {
            JobAction::Pause
        } else {
            JobAction::Resume
        };
        self.manage(move |m| async move {
            let job: JobId = key
                .parse()
                .map_err(|_| MeshError::NotFound("no such download".into()))?;
            m.control(device.parse()?, job, action).await
        })
        .await
    }

    /// Copy the finished file of a download on another device to this one.
    pub async fn copy_here(&self, device: String, key: String) {
        self.on_rt(move |c| async move {
            let found = {
                let d = lock(&c.devices);
                d.jobs.get(&device).and_then(|l| {
                    let j = l.jobs.iter().find(|j| j.id.to_string() == key)?;
                    let i = ndm_view::JobInput::from(j);
                    Some((j.id, l.name.clone(), i.filename, i.size))
                })
            };
            if let Some((job, name, file, size)) = found {
                c.add_copy(device, name, job, file, size).await;
                c.device_wake.notify_one();
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_published_file_keeps_the_checksum_it_was_downloaded_with() {
        let f = FinishedFile {
            path: "/private/f".into(),
            size: 4,
            blake3: Some("ab".repeat(32)),
            finished_at_ms: 1,
        };
        let now = Duration::from_secs(9);
        let p = published(f.clone(), "/public/f".into(), 4, now);
        assert_eq!(p.blake3, f.blake3);
        assert_eq!((p.path, p.finished_at_ms), ("/public/f".into(), 9000));
    }

    #[test]
    fn the_downloads_screen_alone_follows_only_linked_devices() {
        let mut s = State::default();
        assert!(!s.follows(true));
        s.listing = true;
        assert!(s.follows(true) && !s.follows(false));
        // The Devices screen asks also before there is anyone: it is where pairing starts.
        s.watching = true;
        assert!(s.follows(false));
    }

    #[test]
    fn the_downloads_screen_lists_what_the_others_have_not_finished() {
        let row = |name: &str, unfinished| RemoteRow {
            device: "d".into(),
            key: name.into(),
            name: name.into(),
            kind: crate::FileKind::Video,
            detail: String::new(),
            percent: String::new(),
            fill: None,
            pause: None,
            moving: false,
            unfinished,
            can_copy: false,
            copying: false,
            copied: false,
        };
        let all = vec![row("Holiday Film.mkv", true), row("notes.txt", false)];
        let names = |filter, query| {
            others_in_list(all.clone(), filter, query)
                .into_iter()
                .map(|r| r.name)
                .collect::<Vec<_>>()
        };
        for filter in [Filter::All, Filter::Downloading] {
            assert_eq!(names(filter, ""), ["Holiday Film.mkv"]);
        }
        for filter in [
            Filter::Waiting,
            Filter::Paused,
            Filter::Failed,
            Filter::Done,
        ] {
            assert!(names(filter, "").is_empty());
        }
        assert_eq!(names(Filter::All, " film  HOLI "), ["Holiday Film.mkv"]);
        assert!(names(Filter::All, "film notes").is_empty());
    }
}
