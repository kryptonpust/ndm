//! This device's side of the group: its keys, its copy of the membership log, the endpoint
//! and the connections to the others.

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::future::{BoxFuture, join_all};
use iroh::address_lookup::{AddressLookup, EndpointData};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, TransportAddr};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};
use ndm_proto::{
    Capabilities, DeviceList, DeviceLogEntry, DeviceSettings, DeviceView, JobAction, JobList,
    JobView, Role, SubmitResponse, UpdateDevice,
};
use ndm_store::Store;
use ndm_types::JobId;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{Notify, Semaphore, watch};
use tokio_util::sync::CancellationToken;

use crate::channel::{Channel, ChannelHandler};
use crate::group::{Device, GroupLog, Held, MAX_PER_MESSAGE, SignedEntry, batch_len};
use crate::identity::{DeviceId, Identity, KeySeal};
use crate::pairing::Pairing;
use crate::pull::Pull;
use crate::serve::{Hashes, Limits};
use crate::session::{self, ALPN, PAIR_ALPN, PeerConn, Side, close};
use crate::wire::{
    Addrs, Answer, Call, EventFrame, Hello, Introduce, Proof, RemoteJob, SMALL, SyncAnswer, Welcome,
};
use crate::{Host, MeshError, MeshNet, lock, wire};

/// Longest wait for a direct connection.
const DIAL: Duration = Duration::from_secs(6);
/// The same when only asking how a device is.
const PROBE: Duration = Duration::from_secs(5);
/// Longest wait for each side's part of the handshake.
pub(crate) const HANDSHAKE: Duration = Duration::from_secs(10);
/// Longest silence while waiting for an answer.
const ANSWER: Duration = Duration::from_secs(20);
/// How often devices that are not connected are tried again.
const RETRY: Duration = Duration::from_secs(60);
/// Handshakes at the same time, all strangers together.
const HANDSHAKES: usize = 32;
const CONNS_PER_PEER: usize = 4;
const ADDRS_KEPT: usize = 8;
/// Entries taken from a device before others get at the group again.
const TAKE_AT_ONCE: usize = 16;
/// Largest `Push`, below [`wire::REQUEST`].
const PUSH_BYTES: usize = 3 << 20;
const SETTINGS_KEY: &str = "mesh_settings";
const PORT_KEY: &str = "mesh_port";
/// mDNS service name (`_ndm-mesh1._udp.local`).
const MDNS_SERVICE: &str = "ndm-mesh1";

/// How this device takes part.
#[derive(Debug, Clone)]
pub struct MeshConfig {
    /// How it reaches the network.
    pub net: MeshNet,
    /// The file with this device's private keys.
    pub identity_file: PathBuf,
    /// What protects that file beyond its access rights. `None`: it holds the keys as they are.
    pub seal: Option<Arc<dyn KeySeal>>,
    /// How long a pairing code works.
    pub pairing_ttl: Duration,
}

impl MeshConfig {
    /// The usual settings.
    pub fn new(net: MeshNet, identity_file: PathBuf) -> Self {
        Self {
            net,
            identity_file,
            seal: None,
            pairing_ttl: Duration::from_secs(120),
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub me: Option<Arc<Identity>>,
    pub group: Option<GroupLog>,
}

impl State {
    pub fn device(&self, id: DeviceId) -> Option<&Device> {
        self.group.as_ref()?.members().get(&id)
    }

    fn myself(&self) -> Option<&Device> {
        self.device(self.me.as_ref()?.id())
    }

    /// The other devices, without removed ones.
    pub fn others(&self) -> Vec<Device> {
        let me = self.me.as_ref().map(|m| m.id());
        self.group
            .iter()
            .flat_map(|g| g.members().values())
            .filter(|d| !d.removed && Some(d.id()) != me)
            .cloned()
            .collect()
    }

    fn is_removed(&self) -> bool {
        self.myself().is_some_and(|d| d.removed)
    }

    /// Write down entries the group already has in memory. If that fails, go back to what is
    /// on disk: the two must not differ.
    pub fn commit(
        &mut self,
        store: &Store,
        new: &[(String, SignedEntry)],
    ) -> Result<(), MeshError> {
        persist(store, new).inspect_err(|_| {
            self.group = load_group(store).ok().flatten();
        })
    }

    /// In a group with somebody else in it.
    pub fn is_paired(&self) -> bool {
        self.myself().is_some_and(|d| !d.removed) && !self.others().is_empty()
    }
}

/// A copy of the group with what an unknown node brought.
struct Brought {
    group: GroupLog,
    /// Entries the group had when it was copied.
    before: usize,
    new: Vec<(String, SignedEntry)>,
}

/// The open endpoint.
pub(crate) struct Node {
    pub endpoint: Endpoint,
    /// Where mDNS saw nodes. Only members' addresses are ever used.
    seen: Mutex<HashMap<EndpointId, BTreeSet<SocketAddr>>>,
    stop: CancellationToken,
}

pub(crate) struct Inner {
    pub cfg: MeshConfig,
    pub store: Store,
    pub host: Arc<dyn Host>,
    pub state: Mutex<State>,
    node: Mutex<Option<Arc<Node>>>,
    /// Held while the endpoint is opened or closed.
    pub switching: tokio::sync::Mutex<()>,
    pub peers: Mutex<HashMap<DeviceId, Vec<Arc<PeerConn>>>>,
    /// One dial at a time per device.
    dialling: Mutex<HashMap<DeviceId, Arc<tokio::sync::Mutex<()>>>>,
    pub pairing: Mutex<Option<Pairing>>,
    pub channels: Mutex<HashMap<String, Arc<dyn ChannelHandler>>>,
    pub pulls: Mutex<HashMap<String, Arc<Pull>>>,
    pub limits: Limits,
    pub hashes: Hashes,
    changed: watch::Sender<u64>,
    wake: Notify,
    pub stopping: CancellationToken,
}

/// This device's side of the mesh. Cheap to clone.
#[derive(Clone)]
pub struct Mesh {
    pub(crate) inner: Arc<Inner>,
}

/// Changes of another device's downloads.
pub struct JobEventStream {
    rx: RecvStream,
    // Ends the stream when dropped.
    _tx: SendStream,
}

impl JobEventStream {
    /// The next frame, never a [`EventFrame::Ping`]; `None` when the stream has ended. Ask
    /// again from the last event seen.
    pub async fn next(&mut self) -> Result<Option<EventFrame>, MeshError> {
        loop {
            let body =
                tokio::time::timeout(ANSWER * 2, wire::recv_bytes(&mut self.rx, wire::LARGE))
                    .await
                    .map_err(|_| MeshError::Network("no answer".into()))??;
            match body {
                None => return Ok(None),
                Some(b) => match serde_json::from_slice(&b)? {
                    EventFrame::Ping => {}
                    f => return Ok(Some(f)),
                },
            }
        }
    }
}

/// `f` over the group and the identity, both of which must exist.
macro_rules! with_group {
    ($state:ident, $me:ident, $group:ident) => {
        let (Some($me), Some($group)) = ($state.me.clone(), $state.group.as_mut()) else {
            return Err(MeshError::NoGroup);
        };
    };
}

impl Mesh {
    /// Read this device's keys and group and, if it is paired with another, go online.
    /// Trouble with either is logged and leaves the mesh off; it never keeps the download
    /// manager from starting. Must run inside a tokio runtime.
    pub fn start(cfg: MeshConfig, store: Store, host: Arc<dyn Host>) -> Self {
        let me = Identity::load(&cfg.identity_file, cfg.seal.as_deref()).unwrap_or_else(|e| {
            tracing::error!(error = %e, "cannot read this device's keys; the mesh is off");
            None
        });
        let group = load_group(&store).unwrap_or_else(|e| {
            tracing::error!(error = %e, "cannot read the device group; the mesh is off");
            None
        });
        let mesh = Self {
            inner: Arc::new(Inner {
                cfg,
                store,
                host,
                state: Mutex::new(State {
                    me: me.map(Arc::new),
                    group,
                }),
                node: Mutex::default(),
                switching: tokio::sync::Mutex::default(),
                peers: Mutex::default(),
                dialling: Mutex::default(),
                pairing: Mutex::default(),
                channels: Mutex::default(),
                pulls: Mutex::default(),
                limits: Limits::default(),
                hashes: Hashes::default(),
                changed: watch::channel(0).0,
                wake: Notify::new(),
                stopping: CancellationToken::new(),
            }),
        };
        let inner = Arc::clone(&mesh.inner);
        tokio::spawn(async move { inner.settle().await });
        mesh
    }

    /// Close every connection and the endpoint.
    pub async fn shutdown(&self) {
        self.inner.stopping.cancel();
        self.inner.close_node().await;
    }

    // ---------------------------------------------------------------- the group

    /// The role of a device that is in the group, this one included.
    pub fn role_of(&self, device: DeviceId) -> Option<Role> {
        lock(&self.inner.state)
            .device(device)
            .filter(|d| !d.removed)
            .map(|d| d.role)
    }

    /// This device's id and keys, once it has any.
    pub fn this_device(&self) -> Option<DeviceId> {
        lock(&self.inner.state).me.as_ref().map(|m| m.id())
    }

    /// The other devices of the group, without removed ones.
    pub fn members(&self) -> Vec<Device> {
        lock(&self.inner.state).others()
    }

    /// Whether another device took this one out of the group.
    pub fn is_removed(&self) -> bool {
        lock(&self.inner.state).is_removed()
    }

    /// Whether a connection to the device is open right now.
    pub fn is_connected(&self, device: DeviceId) -> bool {
        self.inner.live(device).is_some()
    }

    /// How many files other devices are fetching from this one right now.
    pub fn serving(&self) -> usize {
        self.inner.limits.serving()
    }

    /// Changes whenever the group does, or a device connects or disconnects.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.inner.changed.subscribe()
    }

    /// All devices, this one first. With `probe` every other one is asked how it is, which
    /// takes a few seconds when one is off.
    pub async fn list(&self, probe: bool) -> Result<DeviceList, MeshError> {
        let (me, removed, devices) = {
            let st = lock(&self.inner.state);
            let me = st.myself().cloned();
            (me, st.is_removed(), st.others())
        };
        let seen = self.inner.store.mesh_peers()?;
        let views = devices.iter().map(|d| async {
            let capabilities = if probe && !removed {
                // One that is off must not hold up the list for long.
                let ask = self.ask::<Capabilities>(d.id(), Call::Capabilities);
                tokio::time::timeout(PROBE, ask)
                    .await
                    .ok()
                    .and_then(Result::ok)
            } else {
                None
            };
            DeviceView {
                id: d.id().to_string(),
                name: d.name.clone(),
                role: d.role,
                this: false,
                online: capabilities.is_some() || self.is_connected(d.id()),
                last_seen_ms: seen.get(&d.id().to_string()).and_then(|p| p.last_seen_ms),
                capabilities,
            }
        });
        let mut views = join_all(views).await;
        views.sort_by_key(|v| v.name.to_lowercase());
        if let Some(d) = me {
            let own = DeviceView {
                id: d.id().to_string(),
                name: d.name,
                role: d.role,
                this: true,
                online: true,
                last_seen_ms: None,
                capabilities: Some(self.inner.capabilities().await),
            };
            views.insert(0, own);
        }
        Ok(DeviceList {
            enabled: self.inner.node().is_some(),
            removed,
            devices: views,
        })
    }

    /// Find a device by name (upper and lower case are the same), id, or the start of its id.
    pub fn resolve(&self, name: &str) -> Result<Device, MeshError> {
        let st = lock(&self.inner.state);
        let Some(group) = &st.group else {
            return Err(MeshError::NoGroup);
        };
        let name = name.trim();
        let all: Vec<_> = group.members().values().filter(|d| !d.removed).collect();
        let same = |d: &&&Device| d.name.to_lowercase() == name.to_lowercase();
        let mut hits: Vec<_> = all.iter().filter(same).collect();
        if hits.is_empty() && name.len() >= 4 {
            hits = all
                .iter()
                .filter(|d| {
                    let id = d.id().to_string();
                    id.starts_with(name) || id[3..].starts_with(name)
                })
                .collect();
        }
        match hits.as_slice() {
            [one] => Ok((**one).clone()),
            [] => Err(MeshError::NotFound(format!("there is no device {name:?}"))),
            _ => Err(MeshError::Input(format!(
                "several devices are called {name:?}; use the id"
            ))),
        }
    }

    /// Give a device another name or role.
    pub fn update(&self, device: DeviceId, change: &UpdateDevice) -> Result<(), MeshError> {
        {
            let mut st = lock(&self.inner.state);
            with_group!(st, me, group);
            let mut new = Vec::new();
            if let Some(name) = &change.name {
                let taken = group.members().values().any(|d| {
                    !d.removed && d.id() != device && d.name.to_lowercase() == name.to_lowercase()
                });
                if taken {
                    return Err(MeshError::Input(format!(
                        "another device is called {name:?} already"
                    )));
                }
                new.push(group.rename(&me, device, name)?);
            }
            if let Some(role) = change.role {
                if role != Role::Admin {
                    keep_an_admin(group, device)?;
                }
                new.push(group.set_role(&me, device, role)?);
            }
            st.commit(&self.inner.store, &new)?;
        }
        self.inner.group_changed();
        Ok(())
    }

    /// Take another device out, for good: its keys are never accepted again, by any device
    /// that has heard of it.
    pub async fn remove(&self, device: DeviceId) -> Result<(), MeshError> {
        if self.this_device() == Some(device) {
            return self.leave().await;
        }
        {
            let mut st = lock(&self.inner.state);
            with_group!(st, me, group);
            let new = group.remove(&me, device)?;
            st.commit(&self.inner.store, &[new])?;
        }
        // Tell it, so it knows why nobody answers any more. It may not listen, and nothing
        // it asks is answered from here on.
        let conns = lock(&self.inner.peers).get(&device).cloned();
        let conns = conns.unwrap_or_default();
        let told = join_all(conns.iter().map(|pc| self.inner.sync(pc)));
        match tokio::time::timeout(Duration::from_secs(5), told).await {
            Ok(r) if r.iter().any(Result::is_ok) => {}
            _ => tracing::info!("devices: the removed device could not be told"),
        }
        self.inner.group_changed();
        Ok(())
    }

    /// Leave the group and forget it, together with this device's keys.
    pub async fn leave(&self) -> Result<(), MeshError> {
        {
            let mut st = lock(&self.inner.state);
            if st.group.is_none() {
                return Err(MeshError::NoGroup);
            }
            if st.is_paired() {
                with_group!(st, me, group);
                keep_an_admin(group, me.id())?;
                let new = group.remove(&me, me.id())?;
                st.commit(&self.inner.store, &[new])?;
            }
        }
        let conns: Vec<_> = lock(&self.inner.peers)
            .values()
            .flatten()
            .cloned()
            .collect();
        let told = join_all(conns.iter().map(|pc| self.inner.sync(pc)));
        let _ = tokio::time::timeout(Duration::from_secs(3), told).await;
        self.inner.store.clear_group()?;
        match std::fs::remove_file(&self.inner.cfg.identity_file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        *lock(&self.inner.state) = State::default();
        self.inner.close_node().await;
        self.inner.bump();
        Ok(())
    }

    // ----------------------------------------------------------------- settings

    /// This device's settings.
    pub fn settings(&self) -> DeviceSettings {
        self.inner.settings()
    }

    /// Replace them. A new relay address reopens the endpoint.
    pub async fn set_settings(&self, new: DeviceSettings) -> Result<DeviceSettings, MeshError> {
        if let Some(f) = &new.folder
            && !std::path::Path::new(f).is_absolute()
        {
            return Err(MeshError::Input(
                "the folder must be an absolute path".into(),
            ));
        }
        if new.max_file_bytes == Some(0) {
            return Err(MeshError::Input("the largest size cannot be 0".into()));
        }
        relay_of(&new)?;
        let old = self.settings();
        let json = serde_json::to_string(&new)?;
        self.inner.store.set_setting(SETTINGS_KEY, &json)?;
        if old.relay_url != new.relay_url {
            self.inner.close_node().await;
            self.inner.settle().await;
        }
        Ok(new)
    }

    /// What other devices did, or tried to do, here; newest first.
    pub fn log(&self, limit: u32) -> Result<Vec<DeviceLogEntry>, MeshError> {
        let rows = self.inner.store.mesh_log(limit)?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let mut e: DeviceLogEntry = serde_json::from_str(&r.detail).ok()?;
                e.at_ms = r.ts_ms;
                e.job_id = r.job_id;
                Some(e)
            })
            .collect())
    }

    // ------------------------------------------------------------ other devices

    /// Start a download on another device.
    pub async fn submit(
        &self,
        device: DeviceId,
        job: RemoteJob,
    ) -> Result<SubmitResponse, MeshError> {
        self.ask(device, Call::SubmitJob { job: Box::new(job) })
            .await
            .map_err(|e| {
                let name = lock(&self.inner.state)
                    .device(device)
                    .map_or_else(|| "the other device".to_owned(), |d| d.name.clone());
                not_understood(&name, e)
            })
    }

    /// Another device's downloads.
    pub async fn jobs(&self, device: DeviceId) -> Result<JobList, MeshError> {
        self.ask(device, Call::Jobs).await
    }

    /// One download of another device.
    pub async fn job(&self, device: DeviceId, id: JobId) -> Result<JobView, MeshError> {
        self.ask(device, Call::Job { id }).await
    }

    /// Pause, continue or cancel a download on another device.
    pub async fn control(
        &self,
        device: DeviceId,
        id: JobId,
        action: JobAction,
    ) -> Result<JobView, MeshError> {
        self.ask(device, Call::Control { id, action }).await
    }

    /// Follow another device's downloads, from `since` if it still has those events.
    pub async fn job_events(
        &self,
        device: DeviceId,
        since: Option<(String, u64)>,
    ) -> Result<JobEventStream, MeshError> {
        let (_, tx, rx) = self.inner.call(device, Call::JobEvents { since }).await?;
        Ok(JobEventStream { rx, _tx: tx })
    }

    async fn ask<T: DeserializeOwned>(&self, device: DeviceId, call: Call) -> Result<T, MeshError> {
        let (v, ..) = self.inner.call(device, call).await?;
        Ok(serde_json::from_value(v)?)
    }

    /// The address at which the device is reached directly right now; `None` through a
    /// relay or without a connection.
    pub fn address_of(&self, device: DeviceId) -> Option<IpAddr> {
        let pc = self.inner.live(device)?;
        let paths = pc.conn.paths();
        let direct = |a: &TransportAddr| match a {
            TransportAddr::Ip(a) => Some(a.ip().to_canonical()),
            _ => None,
        };
        let used = paths.iter().find(|p| p.is_selected());
        used.and_then(|p| direct(p.remote_addr()))
    }

    /// Write down something another device did here through a channel, for
    /// `ndm devices log`.
    pub fn note(&self, device: DeviceId, action: &str, allowed: bool, detail: &str) {
        let name = lock(&self.inner.state)
            .device(device)
            .map_or_else(|| device.to_string(), |d| d.name.clone());
        if let Err(e) = self
            .inner
            .audit(&name, action, allowed, false, None, detail)
        {
            tracing::warn!(error = %e, "devices: audit log");
        }
    }

    // ----------------------------------------------------------------- channels

    /// Take channels that members open as `name` (see [`crate::Channel`]). Replaces an
    /// earlier handler of that name. Put a version in the name.
    pub fn register_channel(&self, name: &str, handler: Arc<dyn ChannelHandler>) {
        lock(&self.inner.channels).insert(name.to_owned(), handler);
    }

    /// Take no more channels called `name`.
    pub fn unregister_channel(&self, name: &str) {
        lock(&self.inner.channels).remove(name);
    }

    /// Open a channel to another device, connecting to it if need be. Fails with
    /// [`MeshError::Remote`] when nothing there handles `name`.
    pub async fn open_channel(&self, device: DeviceId, name: &str) -> Result<Channel, MeshError> {
        let call = Call::Channel { name: name.into() };
        let (_, tx, rx) = self.inner.call(device, call).await?;
        Ok(Channel::new(device, tx, rx))
    }

    /// Sign something short-lived (a piece hash) with this device's Ed25519 key. `context`
    /// says what is signed, as a constant like `NDM-SWARM-PIECE-V1`; a signature is worth
    /// nothing in another context. Not for anything that must hold for years: those need
    /// both keys.
    pub fn sign(&self, context: &str, message: &[u8]) -> Result<[u8; 64], MeshError> {
        check_context(context)?;
        let me = lock(&self.inner.state)
            .me
            .clone()
            .ok_or(MeshError::NoGroup)?;
        Ok(me.sign_ed25519(context, message))
    }

    /// Check a signature of [`Mesh::sign`] by a device that is in the group now.
    pub fn verify(&self, device: DeviceId, context: &str, message: &[u8], sig: &[u8]) -> bool {
        check_context(context).is_ok()
            && lock(&self.inner.state)
                .device(device)
                .is_some_and(|d| !d.removed && d.keys.verify_ed25519(context, message, sig))
    }
}

/// Contexts of this crate (`NDM-MESH-...`, `NDM-PAIR-...`, `NDM-GROUP-...`) are not for others.
fn check_context(c: &str) -> Result<(), MeshError> {
    let own = ["NDM-MESH-", "NDM-PAIR-", "NDM-GROUP-"];
    if c.is_empty() || c.contains('\0') || own.iter().any(|p| c.starts_with(p)) {
        return Err(MeshError::Input("not a signing context".into()));
    }
    Ok(())
}

fn keep_an_admin(group: &GroupLog, without: DeviceId) -> Result<(), MeshError> {
    let left = group
        .members()
        .values()
        .any(|d| !d.removed && d.role == Role::Admin && d.id() != without);
    if left {
        return Ok(());
    }
    Err(MeshError::Refused(
        "this is the only admin: nobody could add or remove devices any more. Make another device admin first (`ndm devices role NAME admin`)".into(),
    ))
}

fn load_group(store: &Store) -> Result<Option<GroupLog>, MeshError> {
    let entries = store
        .group_log()?
        .iter()
        .map(|e| Ok(serde_json::from_str(e)?))
        .collect::<Result<Vec<SignedEntry>, MeshError>>()?;
    GroupLog::from_entries(entries)
}

pub(crate) fn persist(store: &Store, new: &[(String, SignedEntry)]) -> Result<(), MeshError> {
    let rows = new
        .iter()
        .map(|(h, e)| Ok((h.clone(), serde_json::to_string(e)?)))
        .collect::<Result<Vec<_>, MeshError>>()?;
    Ok(store.append_group_log(&rows)?)
}

fn relay_of(s: &DeviceSettings) -> Result<Option<RelayUrl>, MeshError> {
    s.relay_url
        .as_deref()
        .map(|u| {
            u.parse::<RelayUrl>()
                .ok()
                .filter(|r| matches!(r.scheme(), "https" | "http") && r.has_host())
                .ok_or_else(|| {
                    MeshError::Input(format!("{u:?} is not a relay address (https://...)"))
                })
        })
        .transpose()
}

/// Lets the endpoint announce itself through mDNS, but keeps what mDNS says about others
/// away from it: we look at that ourselves, for members only and never for relays.
#[derive(Debug)]
struct AnnounceOnly(MdnsAddressLookup);

impl AddressLookup for AnnounceOnly {
    fn publish(&self, data: &EndpointData) {
        let ips = data.ip_addrs().map(|a| TransportAddr::Ip(*a)).collect();
        self.0.publish(&EndpointData::new(ips));
    }
}

impl Inner {
    pub fn settings(&self) -> DeviceSettings {
        match self.store.get_setting(SETTINGS_KEY) {
            Ok(Some(json)) => serde_json::from_str(&json).unwrap_or_else(|e| {
                // Unreadable settings must not open anything.
                tracing::error!(error = %e, "stored device settings are unreadable");
                DeviceSettings {
                    accept_jobs: false,
                    help: false,
                    ..DeviceSettings::default()
                }
            }),
            _ => DeviceSettings::default(),
        }
    }

    pub async fn capabilities(&self) -> Capabilities {
        let s = self.settings();
        let folder = s
            .folder
            .map(PathBuf::from)
            .or_else(|| self.host.download_folder());
        // Free space of the folder, or of the nearest one that exists.
        let free_bytes = folder.as_deref().and_then(|f| {
            f.ancestors()
                .find(|a| a.exists())
                .and_then(|a| fs4::available_space(a).ok())
        });
        Capabilities {
            accepts_jobs: s.accept_jobs,
            max_file_bytes: s.max_file_bytes,
            free_bytes,
            ..self.host.capabilities().await
        }
    }

    pub fn bump(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    // ------------------------------------------------------------ the endpoint

    pub fn node(&self) -> Option<Arc<Node>> {
        lock(&self.node).clone()
    }

    /// Whether there is a reason to be online.
    fn is_wanted(&self) -> bool {
        let pairing = lock(&self.pairing).as_ref().is_some_and(Pairing::is_open);
        !self.stopping.is_cancelled() && (pairing || lock(&self.state).is_paired())
    }

    /// Open the endpoint if there is a reason to (a paired device, a pairing going on), close
    /// it if there is none.
    pub async fn settle(self: &Arc<Self>) {
        if !self.is_wanted() {
            let switching = self.switching.lock().await;
            // A pairing may have begun, and opened it, while this waited for its turn.
            if !self.is_wanted() {
                self.close_locked().await;
                return;
            }
            drop(switching);
        }
        if let Err(e) = self.open_node().await {
            tracing::error!(error = %e, "devices: cannot go online");
        }
    }

    pub async fn open_node(self: &Arc<Self>) -> Result<Arc<Node>, MeshError> {
        if self.cfg.net == MeshNet::Off {
            return Err(MeshError::Off);
        }
        let _switching = self.switching.lock().await;
        if let Some(n) = self.node() {
            return Ok(n);
        }
        // Not by a straggler after everything was closed.
        if !self.is_wanted() {
            return Err(MeshError::NoGroup);
        }
        let me = lock(&self.state).me.clone().ok_or(MeshError::NoGroup)?;
        let relay = relay_of(&self.settings())?;
        // The same port as last time, so that known addresses stay good.
        let port = self.store.get_setting(PORT_KEY)?;
        let port: u16 = port.and_then(|p| p.parse().ok()).unwrap_or(0);
        let open = |port| {
            session::bind(
                me.node_key(),
                self.cfg.net,
                port,
                relay.clone(),
                session::pq_only(),
            )
        };
        let mut first = open(port).await;
        // The endpoint before this one lets go of its port a moment after it was closed.
        for _ in 0..10 {
            if first.is_ok() || port == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            first = open(port).await;
        }
        let endpoint = match first {
            Err(e) if port != 0 => {
                tracing::warn!(error = %e, port, "devices: port is taken, using another");
                open(0).await?
            }
            r => r?,
        };
        if let Some(a) = endpoint.bound_sockets().first() {
            self.store.set_setting(PORT_KEY, &a.port().to_string())?;
        }
        let node = Arc::new(Node {
            endpoint,
            seen: Mutex::default(),
            stop: self.stopping.child_token(),
        });
        *lock(&self.node) = Some(Arc::clone(&node));
        tokio::spawn(Arc::clone(self).accept_loop(Arc::clone(&node)));
        tokio::spawn(Arc::clone(self).keep_in_touch(Arc::clone(&node)));
        if self.cfg.net == MeshNet::Lan
            && let Err(e) = self.start_mdns(&node).await
        {
            // Known addresses still work.
            tracing::warn!(error = %e, "devices: no mDNS on this network");
        }
        tracing::info!(addrs = ?node.endpoint.bound_sockets(), "devices: online");
        Ok(node)
    }

    async fn start_mdns(self: &Arc<Self>, node: &Arc<Node>) -> Result<(), MeshError> {
        let failed = |e: String| MeshError::Network(e);
        let mdns = MdnsAddressLookup::builder()
            .service_name(MDNS_SERVICE)
            .discovery_cadence(Duration::from_secs(5))
            .build(node.endpoint.id())
            .map_err(|e| failed(e.to_string()))?;
        node.endpoint
            .address_lookup()
            .map_err(|e| failed(e.to_string()))?
            .add(AnnounceOnly(mdns.clone()));
        let mut events = mdns.subscribe().await;
        let (this, node) = (Arc::clone(self), Arc::clone(node));
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    () = node.stop.cancelled() => return,
                    e = events.next() => e,
                };
                match event {
                    None => return,
                    Some(DiscoveryEvent::Discovered { endpoint_info, .. }) => {
                        let id = endpoint_info.endpoint_id;
                        let member = lock(&this.state)
                            .others()
                            .iter()
                            .any(|d| d.keys.node().is_ok_and(|n| n == id));
                        if member {
                            let addrs = endpoint_info.ip_addrs().copied();
                            lock(&node.seen).insert(id, addrs.take(ADDRS_KEPT).collect());
                            this.wake.notify_one();
                        }
                    }
                    Some(DiscoveryEvent::Expired { endpoint_id }) => {
                        lock(&node.seen).remove(&endpoint_id);
                    }
                    Some(_) => {}
                }
            }
        });
        Ok(())
    }

    pub async fn close_node(&self) {
        let _switching = self.switching.lock().await;
        self.close_locked().await;
    }

    /// [`Self::close_node`] for who holds `switching`.
    async fn close_locked(&self) {
        let Some(node) = lock(&self.node).take() else {
            return;
        };
        node.stop.cancel();
        for pc in lock(&self.peers).drain().flat_map(|(_, v)| v) {
            pc.close(close::BYE, "bye");
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), node.endpoint.close()).await;
        tracing::info!("devices: offline");
    }

    /// Where this device can be reached, once the endpoint has found out.
    pub async fn own_addrs(&self, node: &Node) -> Vec<SocketAddr> {
        for _ in 0..60 {
            let mut a: Vec<_> = node.endpoint.addr().ip_addrs().copied().collect();
            if !a.is_empty() {
                a.sort_by_key(SocketAddr::is_ipv6);
                a.truncate(ADDRS_KEPT);
                return a;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Vec::new()
    }

    async fn accept_loop(self: Arc<Self>, node: Arc<Node>) {
        let slots = Arc::new(Semaphore::new(HANDSHAKES));
        loop {
            let incoming = tokio::select! {
                () = node.stop.cancelled() => return,
                i = node.endpoint.accept() => match i { Some(i) => i, None => return },
            };
            let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
                incoming.refuse();
                continue;
            };
            let this = Arc::clone(&self);
            tokio::spawn(async move {
                let conn =
                    tokio::time::timeout(HANDSHAKE, async { incoming.accept().ok()?.await.ok() });
                let Ok(Some(conn)) = conn.await else {
                    return;
                };
                if conn.alpn() == PAIR_ALPN {
                    if lock(&this.pairing).as_ref().is_some_and(Pairing::is_open) {
                        this.answer_pairing_call(conn, slot).await;
                    } else {
                        this.audit_stranger(&conn, "pair", "no pairing is going on");
                        conn.close(close::NOT_PAIRED.into(), b"no pairing");
                    }
                    return;
                }
                let greeted = tokio::time::timeout(HANDSHAKE, this.answer(&conn)).await;
                drop(slot);
                match greeted {
                    Ok(Ok(device)) => {
                        if let Err(e) = this.connected(conn, device) {
                            tracing::debug!(error = %e, "devices: connection lost at once");
                        }
                    }
                    Ok(Err(e)) => {
                        let code = match e {
                            MeshError::Removed => close::REMOVED,
                            MeshError::NotPaired => close::NOT_PAIRED,
                            _ => close::BAD,
                        };
                        this.audit_stranger(&conn, "connect", &e.to_string());
                        conn.close(code.into(), e.to_string().as_bytes());
                    }
                    Err(_) => conn.close(close::BAD.into(), b"too slow"),
                }
            });
        }
    }

    /// Try the devices that are not connected, now and then and when mDNS sees one. This is
    /// how news of the group (a removal, above all) gets around.
    async fn keep_in_touch(self: Arc<Self>, node: Arc<Node>) {
        while !node.stop.is_cancelled() {
            let missing: Vec<_> = lock(&self.state)
                .others()
                .into_iter()
                .filter(|d| self.live(d.id()).is_none())
                .collect();
            for d in missing {
                let this = Arc::clone(&self);
                tokio::spawn(async move {
                    if let Err(e) = this.connect(&d).await {
                        tracing::debug!(device = %d.name, error = %e, "devices: not connected");
                    }
                });
            }
            tokio::select! {
                () = node.stop.cancelled() => return,
                () = tokio::time::sleep(RETRY) => {}
                () = self.wake.notified() => {
                    // Several announcements at once are one reason to look.
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }

    // ------------------------------------------------------------- connections

    pub fn live(&self, device: DeviceId) -> Option<Arc<PeerConn>> {
        lock(&self.peers)
            .get(&device)?
            .iter()
            .rfind(|c| c.is_open())
            .cloned()
    }

    fn addresses(&self, node: &Node, device: &Device) -> Result<EndpointAddr, MeshError> {
        let id = device.keys.node()?;
        let mut addr = EndpointAddr::new(id);
        for a in lock(&node.seen).get(&id).into_iter().flatten() {
            addr = addr.with_ip_addr(*a);
        }
        if let Some(p) = self.store.mesh_peers()?.get(&device.id().to_string()) {
            for a in p.addrs.iter().filter_map(|a| a.parse().ok()) {
                addr = addr.with_ip_addr(a);
            }
        }
        if let Some(r) = relay_of(&self.settings())? {
            addr = addr.with_relay_url(r);
        }
        Ok(addr)
    }

    /// The open connection to a device, or a new one. (Boxed, like [`Inner::sync`]: opening the
    /// endpoint starts tasks that connect.)
    pub fn connect<'a>(
        self: &'a Arc<Self>,
        device: &'a Device,
    ) -> BoxFuture<'a, Result<Arc<PeerConn>, MeshError>> {
        Box::pin(self.connect_now(device))
    }

    async fn connect_now(self: &Arc<Self>, device: &Device) -> Result<Arc<PeerConn>, MeshError> {
        let id = device.id();
        let gate = Arc::clone(lock(&self.dialling).entry(id).or_default());
        let _one = gate.lock().await;
        if let Some(pc) = self.live(id) {
            return Ok(pc);
        }
        if lock(&self.state).is_removed() {
            return Err(MeshError::Removed);
        }
        let offline = |why: String| MeshError::Offline {
            device: device.name.clone(),
            why,
        };
        let node = self.open_node().await?;
        let addr = self.addresses(&node, device)?;
        if addr.is_empty() {
            return Err(offline("it was not seen on this network".into()));
        }
        let conn = tokio::time::timeout(DIAL, node.endpoint.connect(addr, ALPN))
            .await
            .map_err(|_| offline("no answer".into()))?
            .map_err(|e| offline(e.to_string()))?;
        let greeted = tokio::time::timeout(HANDSHAKE, self.greet(&conn, device)).await;
        match greeted {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                // Why the other side hung up says more than the broken read.
                let e = conn.close_reason().map_or(e, |r| session::lost(&r));
                conn.close(close::BAD.into(), b"handshake failed");
                return Err(match e {
                    MeshError::Network(why) => offline(why),
                    e => e,
                });
            }
            Err(_) => return Err(offline("no answer".into())),
        }
        let pc = self.connected(conn, id)?;
        // Catch up on the group before anything else relies on it.
        if let Err(e) = self.sync(&pc).await {
            tracing::debug!(error = %e, "devices: could not compare the group");
        }
        Ok(pc)
    }

    fn hello(&self) -> Result<(Arc<Identity>, String), MeshError> {
        let st = lock(&self.state);
        let (Some(me), Some(group)) = (&st.me, &st.group) else {
            return Err(MeshError::NoGroup);
        };
        let hello = serde_json::to_string(&Hello {
            v: wire::V,
            group: group.id().to_owned(),
            device: me.id(),
            nonce: hex::encode(crate::random::<32>()?),
        })?;
        Ok((Arc::clone(me), hello))
    }

    /// The dialling side of the handshake.
    async fn greet(&self, conn: &Connection, device: &Device) -> Result<(), MeshError> {
        let (me, mine) = self.hello()?;
        let (mut tx, mut rx) = conn.open_bi().await.map_err(|e| session::lost(&e))?;
        wire::send_bytes(&mut tx, mine.as_bytes()).await?;
        let mut answer: Welcome = wire::recv(&mut rx, SMALL).await?;
        if matches!(answer, Welcome::WhoAreYou) {
            let entries = lock(&self.state)
                .group
                .as_ref()
                .map(GroupLog::proof)
                .unwrap_or_default();
            wire::send(&mut tx, &Introduce { entries }).await?;
            answer = wire::recv(&mut rx, SMALL).await?;
        }
        let Welcome::Hello { hello, sig } = answer else {
            return Err(MeshError::NotPaired);
        };
        self.check_hello(&hello, device.id())?;
        Side::Answer.check(&device.keys, conn, &mine, &hello, &sig)?;
        let sig = Side::Dial.prove(&me, conn, &mine, &hello)?;
        wire::send(&mut tx, &Proof { sig }).await?;
        match wire::recv(&mut rx, SMALL).await? {
            Answer::Ok(_) => Ok(()),
            _ => Err(MeshError::NotPaired),
        }
    }

    fn check_hello(&self, text: &str, from: DeviceId) -> Result<(), MeshError> {
        let h: Hello = serde_json::from_str(text)?;
        if h.v != wire::V {
            return Err(MeshError::Protocol(
                "it speaks another version; update NDM on both devices".into(),
            ));
        }
        let ours = lock(&self.state)
            .group
            .as_ref()
            .is_some_and(|g| g.id() == h.group);
        if !ours || h.device != from {
            return Err(MeshError::NotPaired);
        }
        Ok(())
    }

    /// The answering side. Nothing about this device is said to a node that TLS has not
    /// shown to be a member, except that it speaks this protocol.
    async fn answer(self: &Arc<Self>, conn: &Connection) -> Result<DeviceId, MeshError> {
        let node = conn.remote_id();
        let find = || {
            let st = lock(&self.state);
            let all = st.group.as_ref()?.members();
            all.values()
                .find(|d| d.keys.node().is_ok_and(|n| n == node))
                .cloned()
        };
        let mut device = find();
        // What an unknown node brought, kept only once it has proved to be a member.
        let mut brought = None;
        if device.as_ref().is_some_and(|d| d.removed) {
            return Err(MeshError::Removed);
        }
        let (mut tx, mut rx) = conn.accept_bi().await.map_err(|e| session::lost(&e))?;
        let theirs = wire::recv_bytes(&mut rx, SMALL)
            .await?
            .and_then(|b| String::from_utf8(b).ok())
            .ok_or_else(|| MeshError::Protocol("no hello".into()))?;
        if device.is_none() {
            // Perhaps an admin let it in while we were not connected. Its log would prove it.
            let h: Hello = serde_json::from_str(&theirs)?;
            self.check_hello(&theirs, h.device)?;
            if self.limits.introductions.check().is_err() {
                return Err(MeshError::NotPaired);
            }
            wire::send(&mut tx, &Welcome::WhoAreYou).await?;
            let i: Introduce = wire::recv(&mut rx, wire::REQUEST).await?;
            (device, brought) = self.try_entries(i.entries, node).await?;
        }
        let device = device.ok_or(MeshError::NotPaired)?;
        if device.removed {
            return Err(MeshError::Removed);
        }
        self.check_hello(&theirs, device.id())?;
        let (me, hello) = self.hello()?;
        let sig = Side::Answer.prove(&me, conn, &theirs, &hello)?;
        let mine = hello.clone();
        wire::send(&mut tx, &Welcome::Hello { hello, sig }).await?;
        let proof: Proof = wire::recv(&mut rx, SMALL).await?;
        Side::Dial.check(&device.keys, conn, &theirs, &mine, &proof.sig)?;
        if let Some(brought) = brought {
            self.keep_entries(brought, device.id())?;
        }
        wire::send(&mut tx, &Answer::Ok(Value::Null)).await?;
        Ok(device.id())
    }

    /// Both sides have proved themselves: remember the connection and serve it.
    fn connected(
        self: &Arc<Self>,
        conn: Connection,
        device: DeviceId,
    ) -> Result<Arc<PeerConn>, MeshError> {
        self.remember(device, &conn)?;
        let pc = Arc::new(PeerConn::new(conn, device)?);
        {
            let mut peers = lock(&self.peers);
            let list = peers.entry(device).or_default();
            list.retain(|c| c.is_open());
            if list.len() >= CONNS_PER_PEER {
                list.remove(0).close(close::BUSY, "too many connections");
            }
            list.push(Arc::clone(&pc));
        }
        self.bump();
        let (this, mine) = (Arc::clone(self), Arc::clone(&pc));
        tokio::spawn(async move {
            Arc::clone(&this).serve(Arc::clone(&mine)).await;
            if let Some(list) = lock(&this.peers).get_mut(&device) {
                list.retain(|c| !Arc::ptr_eq(c, &mine));
            }
            this.bump();
        });
        Ok(pc)
    }

    /// Note where the device is reached now, in front of earlier addresses.
    pub fn remember(&self, device: DeviceId, conn: &Connection) -> Result<(), MeshError> {
        let now = conn
            .paths()
            .iter()
            .filter_map(|p| match p.remote_addr() {
                TransportAddr::Ip(a) => Some(a.to_string()),
                _ => None,
            })
            .collect();
        self.remember_addrs(device, now)
    }

    pub fn remember_addrs(&self, device: DeviceId, now: Vec<String>) -> Result<(), MeshError> {
        self.put_addrs(device, now, true)
    }

    /// Where the others were last reached, for a device that may not have met them.
    pub fn known_addrs(&self) -> Result<Addrs, MeshError> {
        let mut known = self.store.mesh_peers()?;
        let others = lock(&self.state).others();
        Ok(others
            .iter()
            .filter_map(|d| Some((d.id(), known.remove(&d.id().to_string())?.addrs)))
            .collect())
    }

    /// Add such hints behind what is known here.
    pub fn take_addrs(&self, hints: Addrs) -> Result<(), MeshError> {
        let others = lock(&self.state).others();
        for (device, addrs) in hints {
            if others.iter().any(|d| d.id() == device) {
                self.put_addrs(device, addrs, false)?;
            }
        }
        Ok(())
    }

    fn put_addrs(&self, device: DeviceId, new: Vec<String>, seen: bool) -> Result<(), MeshError> {
        let device = device.to_string();
        let old = self.store.mesh_peers()?.remove(&device);
        let old = old.map(|p| p.addrs).unwrap_or_default();
        let addrs = if seen { [new, old] } else { [old, new] }.concat();
        let mut kept: Vec<String> = Vec::new();
        for a in addrs {
            if a.parse::<SocketAddr>().is_ok() && !kept.contains(&a) && kept.len() < ADDRS_KEPT {
                kept.push(a);
            }
        }
        Ok(self.store.put_mesh_peer(&device, &kept, seen)?)
    }

    // ----------------------------------------------------------------- the group

    /// Who `node` would be with these entries added to a copy of the group, and that copy.
    /// Nothing is stored.
    async fn try_entries(
        self: &Arc<Self>,
        mut entries: Vec<SignedEntry>,
        node: EndpointId,
    ) -> Result<(Option<Device>, Option<Brought>), MeshError> {
        entries.truncate(MAX_PER_MESSAGE);
        let group = lock(&self.state).group.clone();
        let Some(mut group) = group else {
            return Ok((None, None));
        };
        tokio::task::spawn_blocking(move || {
            let before = group.len();
            let new = group.merge(&entries);
            let is_it = |d: &&Device| d.keys.node().is_ok_and(|n| n == node);
            let all = || group.members().values().filter(is_it);
            let device = all().find(|d| !d.removed).or_else(|| all().next());
            let device = device.cloned();
            let brought = (!new.is_empty()).then_some(Brought { group, before, new });
            (device, brought)
        })
        .await
        .map_err(|e| MeshError::Protocol(e.to_string()))
    }

    /// Store what [`Self::try_entries`] found new, if `device` is a member with it.
    fn keep_entries(self: &Arc<Self>, brought: Brought, device: DeviceId) -> Result<(), MeshError> {
        {
            let mut st = lock(&self.state);
            let now = st.group.as_ref().ok_or(MeshError::NoGroup)?;
            let (group, new) = if now.id() == brought.group.id() && now.len() == brought.before {
                (brought.group, brought.new)
            } else {
                // The group changed meanwhile: add them to what it is now.
                let mut group = now.clone();
                let new: Vec<_> = brought.new.into_iter().map(|(_, e)| e).collect();
                let new = group.merge(&new);
                (group, new)
            };
            if group.members().get(&device).is_none_or(|d| d.removed) {
                return Err(MeshError::NotPaired);
            }
            st.group = Some(group);
            st.commit(&self.store, &new)?;
        }
        self.group_changed();
        Ok(())
    }

    /// Take over membership entries from `from`, a device that has proved who it is, as long
    /// as it is in the group: what a removed device hands over is not stored.
    pub async fn take_entries(
        self: &Arc<Self>,
        from: DeviceId,
        mut entries: Vec<SignedEntry>,
    ) -> Result<(), MeshError> {
        entries.truncate(MAX_PER_MESSAGE);
        if entries.is_empty() {
            return Ok(());
        }
        let this = Arc::clone(self);
        // Checking signatures and writing to disk.
        let changed = tokio::task::spawn_blocking(move || -> Result<bool, MeshError> {
            let (mut held, mut changed) = (Held::default(), false);
            // In parts: checking thousands must not keep everything else waiting.
            for part in entries.chunks(TAKE_AT_ONCE) {
                let mut st = lock(&this.state);
                if st.device(from).is_none_or(|d| d.removed) {
                    break;
                }
                let Some(group) = st.group.as_mut() else {
                    break;
                };
                let new = group.merge_part(part, &mut held);
                st.commit(&this.store, &new)?;
                changed |= !new.is_empty();
                drop(st);
                std::thread::yield_now();
            }
            Ok(changed)
        })
        .await
        .map_err(|e| MeshError::Protocol(e.to_string()))??;
        if changed {
            self.group_changed();
        }
        Ok(())
    }

    /// The log has new entries: hang up on whoever is out, tell the others.
    pub fn group_changed(self: &Arc<Self>) {
        self.bump();
        let (removed, others) = {
            let st = lock(&self.state);
            let others: BTreeSet<_> = st.others().iter().map(Device::id).collect();
            (st.is_removed(), others)
        };
        let conns: Vec<_> = lock(&self.peers).values().flatten().cloned().collect();
        for pc in conns {
            if removed || !others.contains(&pc.device) {
                pc.close(close::REMOVED, "removed");
            } else if pc.is_open() {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(e) = this.sync(&pc).await {
                        tracing::debug!(error = %e, "devices: could not tell about the group");
                    }
                });
            }
        }
        let this = Arc::clone(self);
        tokio::spawn(async move { this.settle().await });
        self.wake.notify_one();
    }

    /// Bring both logs to the same entries.
    pub fn sync<'a>(self: &'a Arc<Self>, pc: &'a PeerConn) -> BoxFuture<'a, Result<(), MeshError>> {
        Box::pin(self.sync_now(pc))
    }

    async fn sync_now(self: &Arc<Self>, pc: &PeerConn) -> Result<(), MeshError> {
        let have = lock(&self.state)
            .group
            .as_ref()
            .map(GroupLog::hashes)
            .unwrap_or_default();
        let addrs = self.known_addrs()?;
        let (v, ..) = self.call_on(pc, Call::Sync { have, addrs }).await?;
        let a: SyncAnswer = serde_json::from_value(v)?;
        if !a.want.is_empty() {
            let mut entries = lock(&self.state)
                .group
                .as_ref()
                .map(|g| g.pick(&a.want))
                .unwrap_or_default();
            while !entries.is_empty() {
                let rest = entries.split_off(batch_len(&entries, PUSH_BYTES));
                self.call_on(pc, Call::Push { entries }).await?;
                entries = rest;
            }
        }
        self.take_entries(pc.device, a.entries).await?;
        // After the entries: they may be about a device that is new here.
        self.take_addrs(a.addrs)
    }

    // ----------------------------------------------------------------- requests

    /// Ask a device something, connecting if need be. The streams are for what follows the
    /// answer.
    pub async fn call(
        self: &Arc<Self>,
        device: DeviceId,
        call: Call,
    ) -> Result<(Value, SendStream, RecvStream), MeshError> {
        let d = {
            let st = lock(&self.state);
            st.device(device).filter(|d| !d.removed).cloned()
        }
        .ok_or_else(|| MeshError::NotFound("there is no such device".into()))?;
        let mut again = true;
        loop {
            let pc = self.connect(&d).await?;
            let r = match pc.open(call.clone()).await {
                Ok(streams) => self.answer_of(&d.name, streams).await,
                // The connection had died unnoticed: the request never left.
                Err(MeshError::Network(_)) if std::mem::take(&mut again) => {
                    pc.close(close::BYE, "stale");
                    continue;
                }
                Err(e) => Err(e),
            };
            return r.map_err(|e| match e {
                MeshError::Network(why) => {
                    pc.close(close::BYE, "no answer");
                    MeshError::Offline {
                        device: d.name.clone(),
                        why,
                    }
                }
                e => e,
            });
        }
    }

    async fn call_on(
        &self,
        pc: &PeerConn,
        call: Call,
    ) -> Result<(Value, SendStream, RecvStream), MeshError> {
        let streams = pc.open(call).await?;
        self.answer_of("the other device", streams).await
    }

    async fn answer_of(
        &self,
        device: &str,
        (tx, mut rx): (SendStream, RecvStream),
    ) -> Result<(Value, SendStream, RecvStream), MeshError> {
        loop {
            let a = tokio::time::timeout(ANSWER, wire::recv(&mut rx, wire::LARGE))
                .await
                .map_err(|_| MeshError::Network("no answer".into()))??;
            match a {
                Answer::Wait => {}
                Answer::Ok(v) => return Ok((v, tx, rx)),
                Answer::Err(refusal) => {
                    return Err(MeshError::Remote {
                        device: device.to_owned(),
                        refusal,
                    });
                }
            }
        }
    }
}

/// A device hangs up on a download it cannot read, which is what an older NDM does with a
/// kind it does not know.
pub(crate) fn not_understood(device: &str, e: MeshError) -> MeshError {
    match e {
        MeshError::Ended => MeshError::Refused(format!(
            "NDM on {device} could not read this download. It may be an older version: update NDM there, then try again"
        )),
        e => e,
    }
}

/// When something last happened, per key.
pub(crate) type LastTimes<K> = Mutex<HashMap<K, Instant>>;
