//! Devices in one process, each with its own engine, database and mesh node, connected over
//! real encrypted connections on loopback, and a source that gives each of them (known by
//! its `User-Agent`) a line of its own.
#![allow(dead_code, missing_docs, clippy::expect_used)]

#[path = "../../../ndm-swarm/tests/common/server.rs"]
pub mod server;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use ndm_engine::{Engine, EngineConfig, JobOutcome, Progress};
use ndm_mesh::{EventFrame, FinishedFile, Host, Mesh, MeshConfig, MeshNet, Refusal, RefusalCode};
use ndm_proto::{
    Capabilities, DeviceSettings, JobAction, JobList, JobView, JoinDevices, PairingState, Role,
    StartPairing, SubmitResponse,
};
use ndm_store::Store;
use ndm_swarm::{Power, Throttle};
use ndm_together::{Config, Together};
use ndm_types::{JobId, JobRequest, TogetherInfo};
use server::Server;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use url::Url;

pub const MIB: usize = 1 << 20;

/// The mesh wants a download manager around it; nothing here asks it for anything.
pub struct NoHost;

pub fn nothing<T>() -> Result<T, Refusal> {
    Err(Refusal::new(RefusalCode::NotFound, "nothing here"))
}

#[async_trait]
impl Host for NoHost {
    async fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
    fn download_folder(&self) -> Option<PathBuf> {
        None
    }
    async fn submit(&self, _: JobRequest, _: bool) -> Result<SubmitResponse, Refusal> {
        nothing()
    }
    async fn jobs(&self) -> Result<JobList, Refusal> {
        nothing()
    }
    async fn job(&self, _: JobId) -> Result<JobView, Refusal> {
        nothing()
    }
    async fn control(&self, _: JobId, _: JobAction) -> Result<JobView, Refusal> {
        nothing()
    }
    fn events(&self, _: Option<(String, u64)>) -> BoxStream<'static, EventFrame> {
        Box::pin(futures::stream::empty())
    }
    async fn finished_file(&self, _: JobId) -> Result<FinishedFile, Refusal> {
        nothing()
    }
}

pub struct Node {
    pub name: &'static str,
    pub dir: tempfile::TempDir,
    pub store: Store,
    pub engine: Engine,
    pub mesh: Mesh,
    pub together: Together,
    pub power: watch::Sender<Power>,
    config: MakeConfig,
}

pub type MakeConfig = fn(&Path) -> Config;

/// Quick decisions, for tests.
pub fn quick(dir: &Path) -> Config {
    Config {
        allow_loopback: true,
        baseline: Duration::from_millis(2500),
        judge_after: Duration::from_secs(3),
        ask_timeout: Duration::from_secs(5),
        lost_wait: Duration::from_secs(5),
        ..Config::new(dir.join("help"))
    }
}

impl Node {
    pub async fn new(name: &'static str) -> Self {
        Self::with(name, quick).await
    }

    pub async fn with(name: &'static str, config: MakeConfig) -> Self {
        let dir = tempfile::tempdir().expect("tmp");
        let store = Store::open(&dir.path().join("ndm.db")).expect("store");
        Self::at(name, dir, store, config).await
    }

    pub async fn at(
        name: &'static str,
        dir: tempfile::TempDir,
        store: Store,
        config: MakeConfig,
    ) -> Self {
        let cfg = EngineConfig {
            user_agent: name.into(),
            no_proxy: true,
            together_min_size: 4 << 20,
            together_torrent_min_size: 8 << 20,
            checkpoint_interval: Duration::from_millis(100),
            ..EngineConfig::default()
        };
        // After a restart within one process the last task of the old engine may hold on to
        // the database for a moment.
        let mut tries = 0;
        let engine = loop {
            match Engine::new(cfg.clone(), store.clone()) {
                Ok(e) => break e,
                Err(e) if tries == 100 => panic!("{e}"),
                Err(_) => tries += 1,
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let mesh = Mesh::start(
            MeshConfig::new(MeshNet::Loopback, dir.path().join("keys.json")),
            store.clone(),
            Arc::new(NoHost),
        );
        let power = watch::channel(Power::default()).0;
        let now = power.subscribe();
        let together = Together::start(
            &engine,
            &mesh,
            config(dir.path()),
            Arc::new(move || *now.borrow()),
        );
        Self {
            name,
            dir,
            store,
            engine,
            mesh,
            together,
            power,
            config,
        }
    }

    pub async fn stop(&self) {
        self.together.shutdown().await;
        self.mesh.shutdown().await;
    }

    pub async fn restart(self) -> Self {
        self.stop().await;
        let Self {
            name,
            dir,
            store,
            engine,
            mesh,
            together,
            power,
            config,
        } = self;
        // The database is in use by one engine at a time.
        drop((store, engine, mesh, together, power));
        let store = Store::open(&dir.path().join("ndm.db")).expect("store");
        Self::at(name, dir, store, config).await
    }

    /// All devices are on this computer: only a name tells their lines apart.
    pub async fn on_line(&self, line: &str) {
        self.set(|s| s.line = Some(line.into())).await;
    }

    pub async fn set(&self, f: impl FnOnce(&mut DeviceSettings)) {
        let mut s = self.mesh.settings();
        f(&mut s);
        self.mesh.set_settings(s).await.expect("settings");
    }

    pub async fn pair(&self, other: &Node) {
        let how = StartPairing {
            role: Some(Role::Member),
            name: Some(self.name.into()),
        };
        let code = self.mesh.start_pairing(how).await.expect("offer").code;
        let join = JoinDevices {
            code: code.expect("code"),
            name: Some(other.name.into()),
        };
        other.mesh.join(join).await.expect("join");
        let until = |m: Mesh, want: PairingState| async move {
            for _ in 0..500 {
                if m.pairing().is_some_and(|p| p.state == want) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("no {want:?}: {:?}", m.pairing());
        };
        until(self.mesh.clone(), PairingState::Confirm).await;
        self.mesh.answer_pairing(true).expect("answer");
        until(self.mesh.clone(), PairingState::Done).await;
        until(other.mesh.clone(), PairingState::Done).await;
    }

    pub fn request(&self, url: &Url) -> JobRequest {
        let mut r =
            JobRequest::http_to_dir(url.as_str(), self.dir.path().join("out")).expect("request");
        r.policy.together = Some(ndm_types::Together::default());
        r
    }

    /// Start a download in the background.
    pub fn start(&self, r: &JobRequest) -> Running {
        let id = self.engine.submit(r, false).expect("submit").id;
        self.run(id)
    }

    pub fn run(&self, id: JobId) -> Running {
        let (tx, progress) = watch::channel(Progress::default());
        let pause = CancellationToken::new();
        let (engine, stop) = (self.engine.clone(), pause.clone());
        let task = tokio::spawn(async move { engine.run_job(id, stop, tx).await.expect("run") });
        Running {
            id,
            pause,
            progress,
            task,
        }
    }

    pub fn info(&self, id: JobId) -> TogetherInfo {
        let job = self.store.get_job(id).expect("job");
        job.resolved.and_then(|r| r.together).unwrap_or_default()
    }

    /// Nothing kept for others is left.
    pub async fn is_clean(&self) {
        let dir = self.dir.path().join("help");
        let count = || std::fs::read_dir(&dir).map_or(0, Iterator::count);
        for _ in 0..200 {
            if count() == 0 && self.together.helping() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "{}: {} left, helping {}",
            self.name,
            count(),
            self.together.helping()
        );
    }
}

pub struct Running {
    pub id: JobId,
    pub pause: CancellationToken,
    pub progress: watch::Receiver<Progress>,
    pub task: tokio::task::JoinHandle<JobOutcome>,
}

impl Running {
    pub async fn reaches(&mut self, bytes: usize) {
        let r = self.progress.wait_for(|p| p.bytes_done >= bytes as u64);
        r.await.expect("progress");
    }

    pub async fn done(self, origin: &Server) -> ndm_types::Receipt {
        match self.task.await.expect("task") {
            JobOutcome::Done(r) => {
                assert!(std::fs::read(&r.path).expect("file") == origin.data);
                let part = r.path.with_extension("part");
                assert!(!part.exists() && !ndm_engine::together::journal_of(&part).exists());
                r
            }
            o => panic!("{o:?}"),
        }
    }
}

pub fn data(len: usize) -> bytes::Bytes {
    let mut v = vec![0; len];
    blake3::Hasher::new()
        .update(b"d")
        .finalize_xof()
        .fill(&mut v);
    v.into()
}

/// A file of `mib` MiB, and lines with these speeds in MiB/s.
pub async fn source(mib: usize, lines: &[(&str, usize)]) -> (Arc<Server>, Url) {
    let mut s = Server::new(data(mib * MIB + 12345));
    s.delay = Duration::from_millis(20);
    for (name, speed) in lines {
        let line = Throttle::new((speed * MIB) as u64);
        s.lines.insert((*name).into(), line);
    }
    s.start().await
}

pub fn sent(s: &Server) -> BTreeMap<String, u64> {
    s.by_line.lock().expect("lines").clone()
}

pub fn total(s: &Server) -> f64 {
    s.sent.load(Ordering::Relaxed) as f64 / s.data.len() as f64
}
