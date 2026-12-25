//! Client tests against a real in-process daemon: typed calls, errors, version
//! handshake, and the event stream surviving dropped connections and a daemon restart.
#![allow(missing_docs)]
// Unix sockets / `kill` are used directly here; the Windows transport is covered by ndm-proto.
#![cfg(unix)]

#[path = "../../ndm-engine/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Behavior, Fixture, pattern, sha256_hex, test_config};
use ndm_client::{
    AutoStart, Client, ClientConfig, ClientError, Event, EventStream, JobView, Paths, StreamItem,
};
use ndm_daemon::{Daemon, DaemonConfig, RunningDaemon};
use ndm_types::{ClientScope, JobState};
use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};
use tokio_util::sync::CancellationToken;

struct Td {
    dir: tempfile::TempDir,
    paths: Paths,
    daemon: Option<RunningDaemon>,
}

impl Td {
    async fn start() -> Self {
        Self::start_in(tempfile::tempdir().expect("tmp")).await
    }

    async fn start_in(dir: tempfile::TempDir) -> Self {
        let paths = Paths::in_home(dir.path());
        let daemon = Daemon::start(DaemonConfig {
            paths: paths.clone(),
            engine: test_config(),
            torrent: ndm_daemon::TorrentNet::Local,
            mesh: ndm_daemon::MeshNet::Loopback,
        })
        .await
        .expect("start daemon");
        Self {
            dir,
            paths,
            daemon: Some(daemon),
        }
    }

    async fn stop(mut self) -> tempfile::TempDir {
        self.daemon.take().expect("running").shutdown().await;
        self.dir
    }

    async fn client(&self) -> Client {
        Client::connect(ClientConfig::new(&self.paths))
            .await
            .expect("connect")
    }

    fn request(&self, url: &str) -> ndm_types::JobRequest {
        common::request(url, &self.dir.path().join("out"), 1)
    }
}

async fn until_done(client: &Client, id: ndm_types::JobId) -> JobView {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let j = client.get_job(id).await.expect("get");
        if j.state == JobState::Done {
            return j;
        }
        assert!(Instant::now() < deadline, "timed out: {:?}", j.state);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn typed_calls_cover_the_job_lifecycle() {
    let data = pattern(1 << 20, 81);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            chunk_delay: Duration::from_millis(8),
            ..Behavior::default()
        },
    )
    .await;
    let td = Td::start().await;
    let client = td.client().await;
    assert_eq!(client.daemon_version().api_version, ndm_client::API_VERSION);

    let sub = client
        .submit(&td.request(&fx.url("/file")), false)
        .await
        .expect("submit");
    assert!(sub.created);
    let again = client
        .submit(&td.request(&fx.url("/file")), false)
        .await
        .expect("again");
    assert!(!again.created && again.job.id == sub.job.id, "idempotent");
    let id = sub.job.id;

    // pause / resume by id prefix
    let prefix = &id.to_string()[..8];
    let found = client.find_job(prefix).await.expect("prefix");
    assert_eq!(found.id, id);
    let paused = client.pause(id).await.expect("pause");
    assert_eq!(paused.state, JobState::Paused);
    client.resume(id).await.expect("resume");
    let done = until_done(&client, id).await;
    assert_eq!(done.receipt.expect("receipt").sha256, sha256_hex(&data));

    // errors carry the daemon's code
    let err = client.pause(id).await.expect_err("done job");
    assert_eq!(err.code(), Some(ndm_client::ErrorCode::Conflict), "{err}");
    let err = client
        .get_job(ndm_types::JobId::new())
        .await
        .expect_err("unknown");
    assert_eq!(err.code(), Some(ndm_client::ErrorCode::NotFound));
    assert!(client.find_job("zzzz").await.is_err());

    // settings, tokens, delete
    let mut s = client.settings().await.expect("settings");
    s.max_concurrent_jobs = 3;
    assert_eq!(
        client
            .set_settings(&s)
            .await
            .expect("set")
            .max_concurrent_jobs,
        3
    );
    let minted = client
        .create_token("agent", ClientScope::Agent)
        .await
        .expect("mint");
    let as_agent = Client::connect(ClientConfig::new(&td.paths).with_token(minted.token))
        .await
        .expect("connect with the new token");
    // An agent sees its own downloads only.
    assert_eq!(as_agent.list_jobs().await.expect("list").jobs.len(), 0);
    assert_eq!(as_agent.me().await.expect("me").name, "agent");
    assert_eq!(
        as_agent.list_tokens().await.expect_err("forbidden").code(),
        Some(ndm_client::ErrorCode::Forbidden)
    );
    client.revoke_token(&minted.info.id).await.expect("revoke");
    assert_eq!(
        as_agent.list_jobs().await.expect_err("revoked").code(),
        Some(ndm_client::ErrorCode::Unauthorized)
    );
    client.delete(id).await.expect("delete");
    assert!(client.list_jobs().await.expect("list").jobs.is_empty());
    td.stop().await;
}

#[tokio::test]
async fn connection_problems_have_clear_errors() {
    let dir = tempfile::tempdir().expect("tmp");
    let paths = Paths::in_home(dir.path());
    // Nothing listens.
    let err = Client::connect(ClientConfig::new(&paths))
        .await
        .expect_err("no daemon");
    assert!(matches!(err, ClientError::NotRunning(_)), "{err:?}");
    assert!(err.to_string().contains("ndm daemon"), "{err}");

    // A wrong token is rejected with a typed error.
    let td = Td::start().await;
    let err = Client::connect(ClientConfig::new(&td.paths).with_token("ndm_nope"))
        .await
        .expect("handshake needs no token")
        .list_jobs()
        .await
        .expect_err("401");
    assert_eq!(err.code(), Some(ndm_client::ErrorCode::Unauthorized));
    // A missing token file is explained.
    let mut cfg = ClientConfig::new(&td.paths);
    cfg.token_file = td.dir.path().join("nope");
    let err = Client::connect(cfg).await.expect_err("no token file");
    assert!(matches!(err, ClientError::Token(_)), "{err:?}");
    td.stop().await;
}

/// A daemon that answers `/version` with another API version.
async fn fake_daemon(path: &Path, api_version: u32) {
    let listener = UnixListener::bind(path).expect("bind");
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = tokio::io::AsyncReadExt::read(&mut s, &mut buf).await;
                let body = format!(
                    r#"{{"api_version":{api_version},"daemon_version":"9.9.9","epoch":"e","pid":1,"started_at_ms":0}}"#
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });
}

#[tokio::test]
async fn version_mismatch_is_reported_clearly() {
    let dir = tempfile::tempdir().expect("tmp");
    let paths = Paths::in_home(dir.path());
    std::fs::create_dir_all(paths.endpoint.parent().expect("dir")).expect("mkdir");
    fake_daemon(&paths.endpoint, ndm_client::API_VERSION + 1).await;
    let err = Client::connect(ClientConfig::new(&paths).with_token("x"))
        .await
        .expect_err("mismatch");
    let ClientError::VersionMismatch {
        daemon_api,
        client_api,
        ..
    } = &err
    else {
        panic!("{err:?}");
    };
    assert_eq!(
        (*daemon_api, *client_api),
        (ndm_client::API_VERSION + 1, ndm_client::API_VERSION)
    );
    let msg = err.to_string();
    assert!(
        msg.contains("9.9.9") && msg.contains("ndm daemon stop"),
        "{msg}"
    );
}

#[tokio::test]
async fn autostart_failures_are_reported() {
    let dir = tempfile::tempdir().expect("tmp");
    let paths = Paths::in_home(dir.path());
    let cfg = |auto: AutoStart| ClientConfig::new(&paths).with_autostart(auto);
    // The executable does not exist.
    let err = Client::connect(cfg(AutoStart::new(dir.path().join("no-such-ndm"), vec![])))
        .await
        .expect_err("spawn fails");
    assert!(matches!(err, ClientError::AutoStart(_)), "{err:?}");
    // It runs but never opens the socket.
    let mut auto = AutoStart::new("sleep", vec!["5".into()]);
    auto.timeout = Duration::from_millis(300);
    let err = Client::connect(cfg(auto)).await.expect_err("timeout");
    assert!(err.to_string().contains("did not answer"), "{err}");
}

/// A socket proxy in front of the daemon that can sever every open connection
/// and refuse new ones, to simulate a dropped link.
struct Proxy {
    path: PathBuf,
    cut: Arc<Mutex<CancellationToken>>,
    down: Arc<std::sync::atomic::AtomicBool>,
}

impl Proxy {
    fn start(path: PathBuf, upstream: PathBuf) -> Self {
        let listener = UnixListener::bind(&path).expect("proxy bind");
        let cut = Arc::new(Mutex::new(CancellationToken::new()));
        let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (cut2, down2) = (cut.clone(), down.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = listener.accept().await else {
                    return;
                };
                if down2.load(std::sync::atomic::Ordering::SeqCst) {
                    continue; // refuse: drop the connection
                }
                let token = cut2.lock().expect("lock").clone();
                let upstream = upstream.clone();
                tokio::spawn(async move {
                    let Ok(mut server) = UnixStream::connect(upstream).await else {
                        return;
                    };
                    tokio::select! {
                        () = token.cancelled() => {}
                        _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}
                    }
                });
            }
        });
        Self { path, cut, down }
    }

    /// Sever every open connection (new ones are accepted again).
    fn cut(&self) {
        let mut g = self.cut.lock().expect("lock");
        g.cancel();
        *g = CancellationToken::new();
    }

    fn set_down(&self, down: bool) {
        self.down.store(down, std::sync::atomic::Ordering::SeqCst);
    }
}

async fn next_item(s: &mut EventStream) -> StreamItem {
    tokio::time::timeout(Duration::from_secs(15), s.next())
        .await
        .expect("stream stalled")
        .expect("stream error")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn event_stream_reconnects_and_resumes_without_gaps_or_duplicates() {
    let fx = Fixture::start(vec![pattern(300_000, 82)], Behavior::default()).await;
    let td = Td::start().await;
    let direct = td.client().await;

    // The streaming client reaches the daemon through the proxy.
    let proxy = Proxy::start(td.dir.path().join("proxy.sock"), td.paths.endpoint.clone());
    let mut cfg = ClientConfig::new(&td.paths);
    cfg.endpoint = proxy.path.clone();
    let via = Client::connect(cfg).await.expect("connect via proxy");

    let list = via.list_jobs().await.expect("list");
    let mut stream = via.events(Some((list.epoch.clone(), list.seq)));
    assert!(matches!(
        next_item(&mut stream).await,
        StreamItem::Connected {
            reconnected: false,
            ..
        }
    ));

    let job_a = direct
        .submit(&td.request(&fx.url("/file?a")), false)
        .await
        .expect("a")
        .job
        .id;
    let mut seqs = Vec::new();
    let mut reconnects = 0;
    let mut outages = 0;
    let mut a_done = false;
    while !a_done {
        match next_item(&mut stream).await {
            StreamItem::Event(e) => {
                seqs.push(e.seq);
                a_done = matches!(&e.event, Event::JobChanged { job } if job.id == job_a && job.state == JobState::Done);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    // The link drops and stays down while more happens.
    proxy.set_down(true);
    proxy.cut();
    let job_b = direct
        .submit(&td.request(&fx.url("/file?b")), false)
        .await
        .expect("b")
        .job
        .id;
    until_done(&direct, job_b).await;
    proxy.set_down(false);

    // The stream reconnects by itself and delivers what it missed.
    let mut b_done = false;
    while !b_done {
        match next_item(&mut stream).await {
            StreamItem::Event(e) => {
                seqs.push(e.seq);
                b_done = matches!(&e.event, Event::JobChanged { job } if job.id == job_b && job.state == JobState::Done);
            }
            StreamItem::Connected { reconnected, .. } => {
                assert!(reconnected);
                reconnects += 1;
            }
            StreamItem::Resync { reason } => panic!("nothing should be lost: {reason}"),
            StreamItem::Disconnected { .. } => outages += 1,
        }
    }
    assert_eq!(reconnects, 1);
    assert_eq!(
        outages, 1,
        "one Disconnected per outage, however many retries"
    );
    assert_eq!(seqs[0], list.seq + 1);
    assert!(
        seqs.windows(2).all(|w| w[1] == w[0] + 1),
        "events must be contiguous (no gap, no duplicate): {seqs:?}"
    );
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn event_stream_asks_for_a_resync_after_a_daemon_restart() {
    let fx = Fixture::start(vec![pattern(100_000, 83)], Behavior::default()).await;
    let td = Td::start().await;
    let client = td.client().await;
    let job = client
        .submit(&td.request(&fx.url("/file")), false)
        .await
        .expect("submit")
        .job
        .id;
    until_done(&client, job).await;
    let list = client.list_jobs().await.expect("list");
    let mut stream = client.events(Some((list.epoch.clone(), list.seq)));
    assert!(matches!(
        next_item(&mut stream).await,
        StreamItem::Connected { .. }
    ));

    let dir = td.stop().await;
    let td = Td::start_in(dir).await;
    let mut saw = Vec::new();
    loop {
        match next_item(&mut stream).await {
            StreamItem::Connected {
                epoch, reconnected, ..
            } => {
                assert!(reconnected);
                assert_ne!(epoch, list.epoch, "a new daemon run has a new epoch");
                saw.push("connected");
            }
            StreamItem::Resync { .. } => {
                saw.push("resync");
                break;
            }
            StreamItem::Disconnected { .. } => saw.push("disconnected"),
            // The final `job_changed` of the finished job may still be in flight
            // from the old daemon when we took the snapshot: that is legitimate.
            StreamItem::Event(e) => assert_eq!(e.epoch, list.epoch, "{e:?}"),
        }
    }
    assert_eq!(saw, ["disconnected", "connected", "resync"]);
    // After re-listing, the stream continues with the new daemon's events.
    let fresh = client.list_jobs().await.expect("relist");
    assert_eq!(fresh.jobs.len(), 1, "the finished job survived the restart");
    assert_ne!(fresh.epoch, list.epoch);
    let second = client
        .submit(&td.request(&fx.url("/file?2")), false)
        .await
        .expect("second")
        .job
        .id;
    loop {
        if let StreamItem::Event(e) = next_item(&mut stream).await
            && matches!(&e.event, Event::JobAdded { job } if job.id == second)
        {
            assert_eq!(e.epoch, fresh.epoch);
            break;
        }
    }
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_default_agent_starts_limited_and_a_removed_one_stays_removed() {
    let td = Td::start().await;
    let admin = td.client().await;
    let folder = td.dir.path().join("downloads");
    let mut s = admin.settings().await.expect("settings");
    s.default_download_dir = Some(folder.display().to_string());
    admin.set_settings(&s).await.expect("set");

    let cfg = ClientConfig::new(&td.paths);
    let as_default = || cfg.as_agent("default", true);
    let agent = as_default().await.expect("made");
    let me = Client::connect(agent).await.expect("connect").me().await;
    let limits = me.expect("me").limits.expect("an agent has limits");
    assert_eq!(limits.folders, [folder]);

    for a in admin.agents().await.expect("agents") {
        admin.revoke_token(&a.id).await.expect("revoke");
    }
    ndm_client::set_agent_removed(&td.paths.token_file, "default", true).expect("note");
    let e = as_default().await.expect_err("removed");
    assert!(e.to_string().contains("ndm agent set default"), "{e}");
    assert!(admin.agents().await.expect("agents").is_empty());
    ndm_client::set_agent_removed(&td.paths.token_file, "default", false).expect("forget");
    as_default().await.expect("made again");
    td.stop().await;
}
