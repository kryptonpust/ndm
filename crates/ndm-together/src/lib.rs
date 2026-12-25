//! One download, all of a person's devices (`docs/cooperative-download.md`): puts the
//! engine (`ndm-engine`), the connections between devices (`ndm-mesh`) and the sharing of a
//! file (`ndm-swarm`) together.
//!
//! - `target`: this device wants a file. It starts at once by itself, asks the others, lets
//!   them in when they answer, and goes on without those that do not make it faster;
//! - `helper`: another device asks this one for help;
//! - `session`: the connections between the devices of one download;
//! - `lines`: which devices share an internet line, found out without asking anyone outside;
//! - `adapter`: the mesh as `ndm-swarm` wants to see it.
//!
//! Torrents have swarms of their own (`docs/torrent-together.md`): a helper joins with a
//! torrent session of its own as a peer of the asking device.
//!
//! - `torrent`: this device's torrent gets help;
//! - `torrent_helper`: another device asks this one for help with a torrent;
//! - `tunnel`: the connection between their two torrent sessions, over the mesh.

mod adapter;
mod helper;
mod lines;
mod session;
mod target;
mod torrent;
mod torrent_helper;
mod tunnel;
mod wire;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use ndm_engine::Engine;
use ndm_engine::together::{Together as Hook, TogetherEnd, TogetherJob, TorrentHelpJob};
use ndm_mesh::Mesh;
pub use ndm_swarm::Power;
use ndm_swarm::SwarmId;
pub use ndm_torrent::TorrentConfig;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use session::Session;

/// Timings and limits.
#[derive(Debug, Clone)]
pub struct Config {
    /// Where this device keeps parts for others. Whatever an earlier run left there is
    /// removed at the start.
    pub temp: PathBuf,
    /// Downloads of others this device helps with at the same time.
    pub max_helping: usize,
    /// Pieces (of up to 8 MiB) held for one of them: bounds memory and disk.
    pub max_held: usize,
    /// Connections to the source for one of them.
    pub help_connections: usize,
    /// How long a device may take to answer.
    pub ask_timeout: Duration,
    /// First this device downloads alone for so long, to know how fast that is.
    pub baseline: Duration,
    /// How long another device has to show that it is of use.
    pub judge_after: Duration,
    /// How long a device that was lost is waited for.
    pub lost_wait: Duration,
    /// How this device runs torrents, for those it helps with (the folder, the port and
    /// the speed limits are set for each). `None`: it does not help with torrents.
    pub torrent: Option<TorrentConfig>,
    /// As [`Self::judge_after`], for a torrent: it takes longer to get going.
    pub torrent_judge_after: Duration,
    /// Tests only: the peers a helper starts with, instead of those it is given.
    #[doc(hidden)]
    pub torrent_peers: Option<Vec<SocketAddr>>,
    /// Tests only: let others fetch from addresses that mean "this computer".
    #[doc(hidden)]
    pub allow_loopback: bool,
}

impl Config {
    /// The usual values.
    pub fn new(temp: PathBuf) -> Self {
        Self {
            temp,
            max_helping: 2,
            max_held: 16,
            help_connections: 4,
            ask_timeout: Duration::from_secs(10),
            baseline: Duration::from_secs(3),
            judge_after: Duration::from_secs(12),
            lost_wait: Duration::from_secs(60),
            torrent: None,
            torrent_judge_after: Duration::from_secs(30),
            torrent_peers: None,
            allow_loopback: false,
        }
    }
}

/// How the computer is right now.
pub type PowerNow = Arc<dyn Fn() -> Power + Send + Sync>;

pub(crate) struct Inner {
    cfg: Config,
    engine: Engine,
    mesh: Mesh,
    power: PowerNow,
    sessions: Mutex<HashMap<SwarmId, Arc<Session>>>,
    helping: Arc<tokio::sync::Semaphore>,
    /// Torrents of this device that others may connect to, by info-hash.
    asking: torrent::Gates,
    /// Torrents this device helps with.
    helping_torrents: torrent_helper::Running,
    stop: CancellationToken,
    tasks: TaskTracker,
}

/// A place in an engine for [`Together`], taken before the engine starts its first job. A
/// daemon needs it: its queue goes on with interrupted downloads at once, but the mesh can
/// only start after the queue. Those that want help wait for it meanwhile.
pub struct Reserved {
    engine: Engine,
    slot: watch::Sender<Option<Arc<Inner>>>,
}

impl Reserved {
    /// Take the place.
    pub fn new(engine: &Engine) -> Self {
        let (slot, filled) = watch::channel(None);
        engine.set_together(Some(Arc::new(Wanting(filled))));
        Self {
            engine: engine.clone(),
            slot,
        }
    }
}

/// This device's part in downloads done together. Cheap to clone.
#[derive(Clone)]
pub struct Together {
    inner: Arc<Inner>,
}

impl Together {
    /// From now on downloads of `engine` that ask for it are done together with the devices
    /// of `mesh`, and those can ask this one for help.
    pub fn start(engine: &Engine, mesh: &Mesh, cfg: Config, power: PowerNow) -> Self {
        Self::start_in(Reserved::new(engine), mesh, cfg, power)
    }

    /// [`Self::start`] in a place taken before.
    pub fn start_in(place: Reserved, mesh: &Mesh, cfg: Config, power: PowerNow) -> Self {
        let Reserved { engine, slot } = place;
        ndm_swarm::remove_leftovers(&cfg.temp);
        torrent_helper::remove_leftovers(&cfg.temp);
        let inner = Arc::new(Inner {
            helping: Arc::new(tokio::sync::Semaphore::new(cfg.max_helping)),
            cfg,
            engine,
            mesh: mesh.clone(),
            power,
            sessions: Mutex::default(),
            asking: torrent::Gates::default(),
            helping_torrents: torrent_helper::Running::default(),
            stop: CancellationToken::new(),
            tasks: TaskTracker::new(),
        });
        mesh.register_channel(wire::ASK, Arc::new(helper::Asked(Arc::clone(&inner))));
        mesh.register_channel(wire::LINK, Arc::new(session::Linked(Arc::clone(&inner))));
        let asked = torrent_helper::Asked(Arc::clone(&inner));
        mesh.register_channel(torrent::ASK, Arc::new(asked));
        let peers = torrent::Connected(Arc::clone(&inner));
        mesh.register_channel(torrent::PEER, Arc::new(peers));
        slot.send_replace(Some(Arc::clone(&inner)));
        Self { inner }
    }

    /// The first half of [`Self::shutdown`], which does not wait: for an owner that is
    /// dropped without one. Otherwise the engine and the mesh would stay alive for good.
    pub fn detach(&self) {
        let i = &self.inner;
        i.stop.cancel();
        // Each of these holds on to the engine and the mesh, and they to it.
        i.mesh.unregister_channel(wire::ASK);
        i.mesh.unregister_channel(wire::LINK);
        i.mesh.unregister_channel(torrent::ASK);
        i.mesh.unregister_channel(torrent::PEER);
        i.engine.set_together(None);
    }

    /// Stop helping, and remove everything kept for others.
    pub async fn shutdown(&self) {
        self.detach();
        let i = &self.inner;
        i.tasks.close();
        if tokio::time::timeout(Duration::from_secs(15), self.inner.tasks.wait())
            .await
            .is_err()
        {
            tracing::warn!("helping other devices did not stop in time");
        }
    }

    /// Downloads of other devices this one helps with right now.
    pub fn helping(&self) -> usize {
        self.inner.cfg.max_helping - self.inner.helping.available_permits()
    }
}

struct Wanting(watch::Receiver<Option<Arc<Inner>>>);

#[async_trait]
impl Hook for Wanting {
    fn reclaim(&self, part: &Path) -> Vec<Range<u64>> {
        ndm_swarm::reclaim(part)
    }

    async fn download(&self, job: TogetherJob) -> TogetherEnd {
        let mut slot = self.0.clone();
        let inner = tokio::select! {
            i = slot.wait_for(Option::is_some) => i.ok().and_then(|i| i.clone()),
            () = job.stop.cancelled() => None,
        };
        match inner {
            Some(i) => target::download(&i, job).await,
            // Stopped before it began: what is there stays as it is.
            None if job.stop.is_cancelled() => TogetherEnd::Paused(ndm_swarm::held(&job.part)),
            None => TogetherEnd::Alone(ndm_swarm::salvage(&job.part)),
        }
    }

    async fn torrent(&self, job: TorrentHelpJob) {
        let mut slot = self.0.clone();
        let inner = tokio::select! {
            i = slot.wait_for(Option::is_some) => i.ok().and_then(|i| i.clone()),
            () = job.stop.cancelled() => None,
        };
        if let Some(i) = inner {
            torrent::get_help(&i, job).await;
        }
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
