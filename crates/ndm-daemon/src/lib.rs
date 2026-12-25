//! The NDM daemon (architecture §2, §5.1): one process per user that owns the
//! engine, the store's driver lock and the job queue, and serves the local API
//! to the desktop app, the CLI and agents.
//!
//! This crate is process wiring only; the API and queue live in `ndm-api`.
//!
//! - [`Daemon::start`] / [`RunningDaemon`]: open the store, take the lock
//!   (single instance), mint the bootstrap token, bind the socket, serve;
//! - [`run`]: the same plus signal handling, what `ndm daemon` executes;
//! - [`logging`]: rolling log file;
//! - [`service`]: per-user service install / uninstall / status.

pub mod logging;
pub mod service;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use ndm_api::{ApiState, EventBus, JobService};
use ndm_engine::{Engine, EngineConfig, EngineError};
pub use ndm_mesh::MeshNet;
use ndm_mesh::{Mesh, MeshConfig};
use ndm_proto::transport::LocalListener;
use ndm_proto::{API_VERSION, Paths, VersionInfo};
use ndm_store::{Store, StoreError, now_ms};
use ndm_together::{Reserved, Together};
use tokio_util::sync::CancellationToken;

/// How long open API connections get to finish after the jobs have stopped.
const SERVER_GRACE: Duration = Duration::from_secs(5);

/// How the BitTorrent side of the daemon reaches the network. The session
/// itself starts with the first torrent job, not with the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TorrentNet {
    /// The real thing: DHT, trackers, a listening port on all interfaces.
    Internet,
    /// Loopback only, no DHT, no trackers, no multicast. For tests: nothing
    /// ever leaves the machine.
    Local,
    /// No BitTorrent: torrent jobs fail with a clear message.
    Off,
}

/// Everything the daemon needs to start.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Where the database, socket, token file and logs live.
    pub paths: Paths,
    /// Engine tunables (cache, checkpoints, ...). `global_bytes_per_sec` falls
    /// back to the stored setting when left unset.
    pub engine: EngineConfig,
    /// How torrent jobs reach the network.
    pub torrent: TorrentNet,
    /// How the person's other devices are reached, once one is paired.
    pub mesh: MeshNet,
}

/// Entry point: [`Daemon::start`].
pub struct Daemon;

/// A started daemon. Dropping it without [`RunningDaemon::shutdown`] aborts
/// the server abruptly (jobs are still recoverable from their checkpoints).
pub struct RunningDaemon {
    service: JobService,
    mesh: Mesh,
    together: Together,
    paths: Paths,
    stop: CancellationToken,
    shutdown_requested: CancellationToken,
    server: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
}

impl Daemon {
    /// Open the store, take the single-instance lock, create the bootstrap
    /// token if needed, bind the local endpoint and start serving.
    ///
    /// Fails if another process already drives the same database.
    pub async fn start(cfg: DaemonConfig) -> Result<RunningDaemon> {
        let DaemonConfig {
            paths,
            mut engine,
            torrent,
            mesh,
        } = cfg;
        let store = Store::open(&paths.db)
            .with_context(|| format!("opening the job database {}", paths.db.display()))?;
        if engine.global_bytes_per_sec.is_none() {
            engine.global_bytes_per_sec = ndm_api::load_settings(&store).global_bytes_per_sec;
        }
        // The lock is the single-instance guard: from here on, any socket
        // file we find is stale.
        let engine = Engine::new(engine, store.clone()).map_err(|e| match e {
            EngineError::Store(StoreError::Locked(_)) => anyhow::anyhow!(
                "another ndm process is already using {} (is the daemon running? try `ndm status`)",
                paths.db.display()
            ),
            e => e.into(),
        })?;
        // Also used when this device helps another with a torrent.
        let torrent_kind = match torrent {
            TorrentNet::Off => None,
            TorrentNet::Internet => Some(ndm_torrent::TorrentConfig::new("")),
            TorrentNet::Local => Some(ndm_torrent::TorrentConfig::local("")),
        };
        let state_dir = paths
            .db
            .parent()
            .map_or_else(|| paths.cache_dir.clone(), |d| d.join("torrent"));
        match torrent {
            TorrentNet::Off => {}
            TorrentNet::Internet => engine.set_torrent_provider(Arc::new(
                ndm_torrent::LazySession::new(ndm_torrent::TorrentConfig::new(&state_dir)),
            )),
            TorrentNet::Local => engine.set_torrent_provider(Arc::new(
                ndm_torrent::LazySession::new(ndm_torrent::TorrentConfig::local(&state_dir)),
            )),
        }
        ndm_api::auth::ensure_bootstrap_token(&store, &paths.token_file)
            .with_context(|| format!("writing {}", paths.token_file.display()))?;
        let listener = LocalListener::bind(&paths.endpoint)
            .with_context(|| format!("listening on {}", paths.endpoint.display()))?;

        let bus = EventBus::new();
        let version = VersionInfo {
            api_version: API_VERSION,
            daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
            epoch: bus.epoch().to_owned(),
            pid: std::process::id(),
            started_at_ms: now_ms(),
        };
        // Before the queue starts, which goes on with interrupted downloads at once.
        let place = Reserved::new(&engine);
        let service = JobService::start_with(engine, bus, automation_options())?;
        // Opens no socket until a device is paired.
        let mesh = Mesh::start(
            MeshConfig::new(mesh, paths.mesh_identity()),
            store,
            Arc::new(service.clone()),
        );
        let conditions = service.clone();
        let together = Together::start_in(
            place,
            &mesh,
            ndm_together::Config {
                torrent: torrent_kind,
                ..ndm_together::Config::new(paths.cache_dir.join("together"))
            },
            // What cannot be told (a desktop has no battery) keeps nobody from helping.
            Arc::new(move || {
                let now = conditions
                    .automation()
                    .map(|a| a.status)
                    .unwrap_or_default();
                ndm_together::Power {
                    metered: now.metered.unwrap_or(false),
                    low_battery: ndm_proto::low_battery(now.on_battery, now.battery_percent),
                }
            }),
        );
        let stop = CancellationToken::new();
        let shutdown_requested = CancellationToken::new();
        let state = ApiState {
            service: service.clone(),
            mesh: mesh.clone(),
            version,
            stop: stop.clone(),
            shutdown_requested: shutdown_requested.clone(),
        };
        let server = tokio::spawn(ndm_api::serve(listener, state));
        tracing::info!(endpoint = %paths.endpoint.display(), db = %paths.db.display(), "daemon started");
        Ok(RunningDaemon {
            service,
            mesh,
            together,
            paths,
            stop,
            shutdown_requested,
            server: Some(server),
        })
    }
}

impl RunningDaemon {
    /// The locations this daemon uses.
    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// The job service (for in-process callers such as tests).
    pub fn service(&self) -> &JobService {
        &self.service
    }

    /// The mesh (for in-process callers: this is where other protocols between the person's
    /// devices register their channels).
    pub fn mesh(&self) -> &Mesh {
        &self.mesh
    }

    /// This device's part in downloads done with several devices.
    pub fn together(&self) -> &Together {
        &self.together
    }

    /// Completes when a client asked for shutdown through `POST /shutdown`.
    pub async fn shutdown_requested(&self) {
        self.shutdown_requested.cancelled().await;
    }

    /// Stop gracefully: running jobs are checkpointed and re-queued, event
    /// streams end, the socket is removed and the store lock released.
    pub async fn shutdown(mut self) {
        tracing::info!("shutting down");
        // Other devices first lose this one's help, then hear from its own downloads that
        // they are no longer needed, and then the connections close.
        self.together.shutdown().await;
        self.service.shutdown().await;
        self.mesh.shutdown().await;
        self.stop.cancel();
        if let Some(mut server) = self.server.take() {
            match tokio::time::timeout(SERVER_GRACE, &mut server).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(e))) => tracing::warn!(error = %e, "server ended with an error"),
                Ok(Err(e)) => tracing::warn!(error = %e, "server task failed"),
                Err(_) => {
                    tracing::warn!("open connections did not close in time; dropping them");
                    server.abort();
                    let _ = server.await;
                }
            }
        }
        tracing::info!("daemon stopped");
    }
}

/// Start the daemon and run until SIGTERM / Ctrl-C (or `POST /shutdown`),
/// then shut down gracefully. This is what `ndm daemon` runs.
pub async fn run(cfg: DaemonConfig) -> Result<()> {
    let daemon = Daemon::start(cfg).await?;
    tokio::select! {
        r = wait_for_signal() => {
            if let Err(e) = r {
                tracing::error!(error = %e, "signal handling failed");
            }
        }
        () = daemon.shutdown_requested() => tracing::info!("shutdown requested by a client"),
    }
    daemon.shutdown().await;
    Ok(())
}

#[cfg(unix)]
async fn wait_for_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut hup = signal(SignalKind::hangup())?;
    tokio::select! {
        _ = term.recv() => tracing::info!("SIGTERM"),
        _ = int.recv() => tracing::info!("SIGINT"),
        _ = hup.recv() => tracing::info!("SIGHUP"),
    }
    Ok(())
}

#[cfg(not(unix))]
async fn wait_for_signal() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

/// Automation settings of a real daemon. The `NDM_TEST_*` variables exist so
/// the end-to-end tests can drive a daemon they start as a separate process;
/// they are not documented user settings.
///
/// - `NDM_TEST_CONDITIONS_FILE`: read "metered" / "on battery" from this file
///   (see `FileConditions`) instead of the operating system;
/// - `NDM_TEST_AUTOMATION_TICK_MS`: look at the clock and conditions this often;
/// - `NDM_TEST_WATCH_SETTLE_MS`: how long a watched file must keep its size.
fn automation_options() -> ndm_api::AutomationOptions {
    let mut o = ndm_api::AutomationOptions::default();
    let ms = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_millis)
    };
    if let Ok(path) = std::env::var("NDM_TEST_CONDITIONS_FILE") {
        o.conditions = Arc::new(ndm_automation::FileConditions::new(path));
    }
    if let Some(t) = ms("NDM_TEST_AUTOMATION_TICK_MS") {
        o.tick = t;
    }
    if let Some(t) = ms("NDM_TEST_WATCH_SETTLE_MS") {
        o.watch.settle = t;
        o.watch.debounce = t;
        o.watch.rescan = t * 5;
    }
    o
}
