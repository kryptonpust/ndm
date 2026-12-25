//! The upgrade test of the M1 plan: an old daemon is still running when the new app
//! starts. The new app must see the handshake fail, stop the old daemon through the
//! API, start the real new daemon and carry on; the reverse (old app, new daemon) must
//! fail with a clear message and leave the daemon alone.
#![allow(missing_docs)]
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use ndm_client::{API_VERSION, AutoStart, Client, ClientConfig, ClientError, Paths};
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "ndm_oldtoken";

/// A daemon of another build: answers `/version` with `api_version`, and exits on an
/// authorised `POST /shutdown` (like the real one).
struct FakeDaemon {
    asked_to_stop: Arc<AtomicBool>,
    done: tokio::task::JoinHandle<()>,
}

impl FakeDaemon {
    fn start(paths: &Paths, api_version: u32) -> Self {
        std::fs::create_dir_all(paths.endpoint.parent().expect("dir")).expect("mkdir");
        std::fs::create_dir_all(paths.token_file.parent().expect("dir")).expect("mkdir");
        std::fs::write(&paths.token_file, TOKEN).expect("token");
        let listener = UnixListener::bind(&paths.endpoint).expect("bind");
        let stop = CancellationToken::new();
        let asked = Arc::new(AtomicBool::new(false));
        let (stop2, asked2) = (stop.clone(), Arc::clone(&asked));
        let app = Router::new()
            .route(
                "/version",
                get(move || async move {
                    axum::Json(serde_json::json!({
                        "api_version": api_version, "daemon_version": "0.0.0-old",
                        "epoch": "e", "pid": 1, "started_at_ms": 0
                    }))
                }),
            )
            .route(
                "/shutdown",
                post(move |h: HeaderMap| async move {
                    let ok = h
                        .get("authorization")
                        .is_some_and(|v| v == format!("Bearer {TOKEN}").as_str());
                    if !ok {
                        return StatusCode::UNAUTHORIZED;
                    }
                    asked2.store(true, Ordering::SeqCst);
                    stop2.cancel();
                    StatusCode::NO_CONTENT
                }),
            );
        let done = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move { stop.cancelled().await })
                .await;
        });
        Self {
            asked_to_stop: asked,
            done,
        }
    }
}

fn config(paths: &Paths, home: &Path) -> ClientConfig {
    let args = vec![
        "--home".into(),
        home.as_os_str().to_owned(),
        "--no-cache".into(),
        "daemon".into(),
    ];
    ClientConfig::new(paths).with_autostart(AutoStart::new(env!("CARGO_BIN_EXE_ndm"), args))
}

fn stop_real_daemon(home: &Path) {
    let _ = Command::new(env!("CARGO_BIN_EXE_ndm"))
        .arg("--home")
        .arg(home)
        .args(["daemon", "stop"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[tokio::test]
async fn new_app_replaces_an_old_daemon_and_the_handshake_then_succeeds() {
    let dir = tempfile::tempdir().expect("tmp");
    let paths = Paths::in_home(dir.path());
    let old = FakeDaemon::start(&paths, API_VERSION - 1);

    // A plain connect refuses the old daemon, naming both builds ...
    let err = Client::connect(ClientConfig::new(&paths))
        .await
        .expect_err("old daemon");
    assert!(
        matches!(err, ClientError::VersionMismatch { daemon_api, .. } if daemon_api == API_VERSION - 1),
        "{err:?}"
    );
    assert!(!old.asked_to_stop.load(Ordering::SeqCst));

    // ... the upgrading connect stops it through the API and starts the real one.
    let client = Client::connect_upgrading(config(&paths, dir.path()))
        .await
        .expect("upgrade");
    assert!(
        old.asked_to_stop.load(Ordering::SeqCst),
        "old daemon was told to stop"
    );
    old.done.await.expect("old daemon exited");
    let v = client.daemon_version();
    assert_eq!(v.api_version, API_VERSION);
    assert_ne!(v.daemon_version, "0.0.0-old");
    // The new daemon works: a real call goes through with the new token.
    assert!(client.list_jobs().await.expect("list").jobs.is_empty());

    stop_real_daemon(dir.path());
}

#[tokio::test]
async fn old_app_meets_a_newer_daemon_and_leaves_it_running() {
    let dir = tempfile::tempdir().expect("tmp");
    let paths = Paths::in_home(dir.path());
    let newer = FakeDaemon::start(&paths, API_VERSION + 1);
    let err = Client::connect_upgrading(config(&paths, dir.path()))
        .await
        .expect_err("newer daemon");
    assert!(
        matches!(err, ClientError::VersionMismatch { daemon_api, .. } if daemon_api == API_VERSION + 1),
        "{err:?}"
    );
    assert!(err.to_string().contains("version mismatch"), "{err}");
    assert!(
        !newer.asked_to_stop.load(Ordering::SeqCst),
        "a newer daemon must not be stopped by an older app"
    );
    newer.done.abort();
}

#[test]
fn update_commands_say_so_when_the_update_site_cannot_be_reached() {
    let dir = tempfile::tempdir().expect("tmp");
    for sub in ["check", "apply"] {
        let out = Command::new(env!("CARGO_BIN_EXE_ndm"))
            .arg("--home")
            .arg(dir.path())
            .args(["update", sub])
            // Nothing listens there: the test asks no real site.
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .expect("run");
        assert!(!out.status.success(), "{sub}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("Couldn't reach the update server"), "{text}");
    }
    // Nothing was downloaded: no update folder.
    let data = Paths::in_home(dir.path()).db;
    assert!(!data.parent().expect("data folder").join("updates").exists());
}
