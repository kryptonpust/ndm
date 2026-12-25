//! End to end against a local HTTP server: a signed feed and an artifact are served,
//! the updater checks, downloads, verifies and installs a fake AppImage. The server is
//! on loopback `http`, which `check_url` only allows under `cfg(test)`; no test
//! contacts anything else.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::routing::get;
use ndm_publisher::SigningKeys;

use super::*;
use crate::feed::{FeedBody, SCHEMA_FEED, sign_feed};
use crate::{CHECK_INTERVAL_SECS, ErrorKind, RETRY_SECS};

const NOW: i64 = 1_800_000_000;

#[derive(Default)]
struct Served {
    feed: Vec<u8>,
    artifact: Vec<u8>,
    /// `(path, user-agent, other header names)` of every request.
    log: Vec<(String, String, Vec<String>)>,
}

type Shared = Arc<Mutex<Served>>;

async fn serve(State(s): State<Shared>, uri: Uri, headers: HeaderMap) -> (StatusCode, Vec<u8>) {
    let mut g = s.lock().expect("lock");
    let ua = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let names = headers.keys().map(|k| k.as_str().to_owned()).collect();
    g.log.push((uri.path().to_owned(), ua, names));
    match uri.path() {
        "/ndm/stable.json" | "/ndm/beta.json" => (StatusCode::OK, g.feed.clone()),
        "/ndm/NDM.AppImage" => (StatusCode::OK, g.artifact.clone()),
        _ => (StatusCode::NOT_FOUND, Vec::new()),
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    key: SigningKeys,
    served: Shared,
    port: u16,
    target: PathBuf,
    cfg: Config,
}

fn digests(bytes: &[u8]) -> (String, String) {
    (
        hex::encode(Sha256::digest(bytes)),
        blake3::hash(bytes).to_hex().to_string(),
    )
}

fn feed(port: u16, version: &str, artifact: &[u8]) -> FeedBody {
    let (sha256, blake3) = digests(artifact);
    FeedBody {
        schema: SCHEMA_FEED.into(),
        channel: "stable".into(),
        version: version.into(),
        released_at: NOW - 10,
        expires_at: NOW + 86_400,
        min_daemon_api: 1,
        artifacts: vec![Artifact {
            os: "linux".into(),
            arch: "x86_64".into(),
            format: "appimage".into(),
            url: format!("http://127.0.0.1:{port}/ndm/NDM.AppImage"),
            size: artifact.len() as u64,
            sha256,
            blake3,
        }],
        notes_url: "https://example.org/notes".into(),
    }
}

impl Rig {
    async fn start(current: &str, new_version: &str, artifact: &[u8]) -> Self {
        let dir = tempfile::tempdir().expect("tmp");
        let served: Shared = Arc::default();
        let app = Router::new()
            .fallback(get(serve))
            .with_state(Arc::clone(&served));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let key = SigningKeys::generate().expect("keygen");
        let target = dir.path().join("NDM.AppImage");
        std::fs::write(&target, b"#!/bin/sh\necho old\n").expect("write");
        let cfg = Config {
            keys: vec![key.public().expect("public")],
            feed_base: Url::parse(&format!("http://127.0.0.1:{port}/ndm")).expect("url"),
            current: Version::parse(current).expect("version"),
            work_dir: dir.path().join("work"),
            prefs_path: dir.path().join("cfg").join("update.json"),
            kind: InstallKind::AppImage {
                path: target.clone(),
            },
            os: "linux".into(),
            arch: "x86_64".into(),
        };
        let rig = Self {
            _dir: dir,
            key,
            served,
            port,
            target,
            cfg,
        };
        rig.publish(&feed(port, new_version, artifact), artifact);
        rig
    }

    fn publish(&self, body: &FeedBody, artifact: &[u8]) {
        let mut g = self.served.lock().expect("lock");
        g.feed = sign_feed(body, &self.key).expect("sign");
        g.artifact = artifact.to_vec();
    }

    fn updater(&self) -> Updater {
        Updater::new(self.cfg.clone()).expect("updater")
    }
}

const NEW_APP: &[u8] = b"#!/bin/sh\necho new\n";

#[tokio::test]
async fn check_download_verify_install_end_to_end() {
    let rig = Rig::start("0.1.0", "0.2.0", NEW_APP).await;
    let up = rig.updater();
    assert!(up.due(NOW), "never checked: a check is due");

    let CheckResult::Available(rel) = up.check_at(NOW).await.expect("check") else {
        panic!("expected an update");
    };
    assert_eq!(rel.version, Version::new(0, 2, 0));
    assert!(matches!(rel.how, HowToUpdate::Download(_)));
    assert_eq!(rel.min_daemon_api, 1);

    // The check is recorded: not due again for a day, rollback guard set.
    assert!(!up.due(NOW + 3_600));
    assert!(up.due(NOW + 86_400 + 7_200));
    assert_eq!(up.prefs().highest(), Some(Version::new(0, 2, 0)));

    let mut last = (0, 0);
    let file = up
        .download(&rel, |d, t| last = (d, t))
        .await
        .expect("download");
    assert_eq!(last, (NEW_APP.len() as u64, NEW_APP.len() as u64));
    assert_eq!(std::fs::read(&file).expect("read"), NEW_APP);

    let out = up
        .install(&rel, &file, vec!["--background".into()])
        .await
        .expect("install");
    let Installed::Relaunch(r) = out else {
        panic!("{out:?}")
    };
    assert_eq!(r.program, rig.target);
    assert_eq!(r.args, vec![OsString::from("--background")]);
    assert_eq!(std::fs::read(&rig.target).expect("read"), NEW_APP);

    // No identifiers: only a User-Agent with the version, no cookie / authorization.
    let g = rig.served.lock().expect("lock");
    assert_eq!(
        g.log.len(),
        2,
        "one feed request, one download: {:?}",
        g.log
    );
    for (_, ua, names) in &g.log {
        assert_eq!(ua, "ndm/0.1.0");
        for n in names {
            assert!(
                !matches!(
                    n.as_str(),
                    "cookie" | "authorization" | "referer" | "x-api-key"
                ),
                "unexpected header {n}"
            );
        }
    }
}

#[tokio::test]
async fn the_running_version_is_up_to_date() {
    let rig = Rig::start("0.2.0", "0.2.0", NEW_APP).await;
    let res = rig.updater().check_at(NOW).await.expect("check");
    assert_eq!(
        res,
        CheckResult::UpToDate {
            latest: Version::new(0, 2, 0)
        }
    );
    // Older feed than the app (e.g. a beta user on the stable channel) is fine too.
    let rig = Rig::start("0.3.0", "0.2.0", NEW_APP).await;
    assert!(matches!(
        rig.updater().check_at(NOW).await.expect("check"),
        CheckResult::UpToDate { .. }
    ));
}

#[tokio::test]
async fn a_changed_artifact_is_refused_and_nothing_is_installed() {
    let rig = Rig::start("0.1.0", "0.2.0", NEW_APP).await;
    let up = rig.updater();
    let CheckResult::Available(rel) = up.check_at(NOW).await.expect("check") else {
        panic!("expected an update");
    };
    let old = std::fs::read(&rig.target).expect("read");
    // Same length, different bytes; shorter; longer.
    for bad in [
        b"#!/bin/sh\necho EVIL\n".to_vec(),
        b"#!/bin/sh\n".to_vec(),
        [NEW_APP, b"extra"].concat(),
    ] {
        rig.served.lock().expect("lock").artifact = bad;
        let err = up.download(&rel, |_, _| {}).await.expect_err("mismatch");
        assert_eq!(err.kind(), ErrorKind::Hash, "{err}");
        let leftovers = std::fs::read_dir(&rig.cfg.work_dir)
            .map(|d| d.count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "no partial or final file is kept");
        assert_eq!(std::fs::read(&rig.target).expect("read"), old);
    }
}

#[tokio::test]
async fn a_file_changed_after_download_is_refused_at_install() {
    let rig = Rig::start("0.1.0", "0.2.0", NEW_APP).await;
    let up = rig.updater();
    let CheckResult::Available(rel) = up.check_at(NOW).await.expect("check") else {
        panic!("expected an update");
    };
    let file = up.download(&rel, |_, _| {}).await.expect("download");
    std::fs::write(&file, b"#!/bin/sh\necho EVIL\n").expect("tamper");
    let err = up.install(&rel, &file, vec![]).await.expect_err("tampered");
    assert_eq!(err.kind(), ErrorKind::Hash, "{err}");
    assert_eq!(
        std::fs::read(&rig.target).expect("read"),
        b"#!/bin/sh\necho old\n"
    );
}

#[tokio::test]
async fn a_forged_or_rolled_back_feed_fails_and_is_not_retried_for_hours() {
    let rig = Rig::start("0.1.0", "0.3.0", NEW_APP).await;
    let up = rig.updater();
    assert!(matches!(
        up.check_at(NOW).await.expect("check"),
        CheckResult::Available(_)
    ));
    // Rollback: a validly signed 0.2.0 feed after 0.3.0 was seen.
    rig.publish(&feed(rig.port, "0.2.0", NEW_APP), NEW_APP);
    let err = up.check_at(NOW + 10).await.expect_err("rollback");
    assert_eq!(err.kind(), ErrorKind::Downgrade, "{err}");
    // A feed signed by someone else.
    let evil = SigningKeys::generate().expect("keygen");
    rig.served.lock().expect("lock").feed =
        sign_feed(&feed(rig.port, "9.9.9", NEW_APP), &evil).expect("sign");
    let err = up.check_at(NOW + 20).await.expect_err("forged");
    assert_eq!(err.kind(), ErrorKind::Signature, "{err}");
    assert_eq!(up.prefs().highest(), Some(Version::new(0, 3, 0)));
    // The failure schedules a retry, but sooner than a day.
    let next = up.prefs().next_check_at.expect("next");
    assert!(next < NOW + 20 + CHECK_INTERVAL_SECS, "{next}");
    assert!(next >= NOW + 20 + RETRY_SECS);
}

#[tokio::test]
async fn a_server_error_is_a_network_problem() {
    let rig = Rig::start("0.1.0", "0.2.0", NEW_APP).await;
    rig.updater()
        .update_prefs(|p| p.feed_base = Some(format!("http://127.0.0.1:{}/nowhere", rig.port)))
        .expect("prefs");
    let err = rig.updater().check_at(NOW).await.expect_err("404");
    assert_eq!(err.kind(), ErrorKind::Network, "{err}");
    assert!(err.to_string().contains("404"), "{err}");
}

#[tokio::test]
async fn package_managed_and_portable_installs_get_a_message_not_a_download() {
    for (kind, expect) in [
        (
            InstallKind::SystemPackage,
            HowToUpdate::PackageManager("Your package manager"),
        ),
        (InstallKind::Flatpak, HowToUpdate::PackageManager("Flathub")),
        (InstallKind::Portable, HowToUpdate::Manual),
    ] {
        let mut rig = Rig::start("0.1.0", "0.2.0", NEW_APP).await;
        rig.cfg.kind = kind;
        let up = rig.updater();
        let CheckResult::Available(rel) = up.check_at(NOW).await.expect("check") else {
            panic!("expected an update");
        };
        assert_eq!(rel.how, expect);
        let err = up.download(&rel, |_, _| {}).await.expect_err("no download");
        assert_eq!(err.kind(), ErrorKind::Malformed);
    }
}

#[tokio::test]
async fn a_release_without_a_build_for_this_system_says_so() {
    let mut rig = Rig::start("0.1.0", "0.2.0", NEW_APP).await;
    rig.cfg.arch = "riscv64".into();
    let CheckResult::Available(rel) = rig.updater().check_at(NOW).await.expect("check") else {
        panic!("expected an update");
    };
    assert_eq!(rel.how, HowToUpdate::NoBuild);
}

#[tokio::test]
async fn the_beta_channel_reads_its_own_feed() {
    let rig = Rig::start("0.1.0", "0.2.0", NEW_APP).await;
    let up = rig.updater();
    up.update_prefs(|p| p.channel = crate::Channel::Beta)
        .expect("prefs");
    // The served file says "stable": a beta check must not accept it.
    let err = up.check_at(NOW).await.expect_err("wrong channel");
    assert_eq!(err.kind(), ErrorKind::Malformed, "{err}");
    let g = rig.served.lock().expect("lock");
    assert_eq!(g.log[0].0, "/ndm/beta.json");
}

#[tokio::test]
async fn without_an_update_key_nothing_is_ever_requested() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let dir = tempfile::tempdir().expect("tmp");
    let cfg = Config {
        keys: Vec::new(),
        feed_base: Url::parse(&format!("http://127.0.0.1:{port}/ndm")).expect("url"),
        current: Version::new(0, 1, 0),
        work_dir: dir.path().join("work"),
        prefs_path: dir.path().join("update.json"),
        kind: InstallKind::Portable,
        os: "linux".into(),
        arch: "x86_64".into(),
    };
    let err = Updater::new(cfg).expect_err("fails closed");
    assert_eq!(err.kind(), ErrorKind::NotConfigured);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        listener.accept().is_err(),
        "no connection may have been made"
    );
    // This tree has a key, so its own config is on.
    let prod = Config::production(dir.path(), dir.path()).expect("config");
    assert!(Updater::new(prod).is_ok());
}

/// GitHub Releases answers a download with a redirect to another host.
#[tokio::test]
async fn a_download_follows_a_redirect_and_is_still_checked() {
    let rig = Rig::start("0.1.0", "0.2.0", NEW_APP).await;
    let to = format!("http://127.0.0.1:{}/ndm/NDM.AppImage", rig.port);
    let app = Router::new().fallback(get(move || async move {
        axum::response::Redirect::temporary(&to)
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let mut body = feed(rig.port, "0.2.0", NEW_APP);
    body.artifacts[0].url = format!("http://127.0.0.1:{port}/v0.2.0/NDM.AppImage");
    let up = rig.updater();
    for (served, good) in [
        (NEW_APP, true),
        (b"#!/bin/sh\necho bad\n".as_slice(), false),
    ] {
        rig.publish(&body, served);
        let CheckResult::Available(rel) = up.check_at(NOW).await.expect("check") else {
            panic!("expected an update");
        };
        assert_eq!(up.download(&rel, |_, _| ()).await.is_ok(), good);
    }
}

#[test]
fn the_feed_address_comes_from_the_channel_and_the_override() {
    let dir = tempfile::tempdir().expect("tmp");
    let key = SigningKeys::generate().expect("keygen");
    let cfg = Config {
        keys: vec![key.public().expect("public")],
        feed_base: Url::parse("https://updates.example/ndm/").expect("url"),
        current: Version::new(0, 1, 0),
        work_dir: dir.path().join("work"),
        prefs_path: dir.path().join("update.json"),
        kind: InstallKind::Portable,
        os: "linux".into(),
        arch: "x86_64".into(),
    };
    let up = Updater::new(cfg).expect("updater");
    let mut p = Prefs::default();
    assert_eq!(
        up.feed_url(&p).expect("url").as_str(),
        "https://updates.example/ndm/stable.json"
    );
    p.channel = crate::Channel::Beta;
    p.feed_base = Some("https://mirror.example/x".into());
    assert_eq!(
        up.feed_url(&p).expect("url").as_str(),
        "https://mirror.example/x/beta.json"
    );
    p.feed_base = Some("http://mirror.example/x".into());
    assert!(up.feed_url(&p).is_err(), "plain http is refused");
}
