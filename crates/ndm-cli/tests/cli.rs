//! End-to-end tests that run the real `ndm` binary against the fixture server:
//! proxy handling from the environment, and the one-process-per-database lock.
#![allow(missing_docs)]

#[path = "../../ndm-engine/tests/common/mod.rs"]
mod common;

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use common::{Behavior, Fixture, pattern};

fn ndm() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ndm"));
    // These tests exercise the embedded engine; daemon mode has its own tests.
    c.arg("--no-daemon");
    // A clean slate: nothing from the developer's or CI's environment may leak in.
    for k in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
        "NDM_DB",
        "NDM_CACHE_DIR",
        "NDM_HOME",
    ] {
        c.env_remove(k);
    }
    c
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.expect("join")
}

fn get(db: &Path, out: &Path, url: &str) -> Command {
    let mut c = ndm();
    c.arg("--db")
        .arg(db)
        .arg("--no-cache")
        .arg("get")
        .arg(url)
        .arg("-o")
        .arg(out)
        .arg("-c")
        .arg("2");
    c
}

fn text(o: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        o.status,
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// `HTTP_PROXY` is honoured: the origin host does not resolve at all
/// (`.invalid`), so the download can only succeed through the proxy. The
/// fixture plays the proxy and records the origin in the `Host` header.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_proxy_from_the_environment_is_used() {
    let data = pattern(300_000, 51);
    let proxy = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let dir = tempfile::tempdir().expect("tmp");
    let (db, out) = (dir.path().join("ndm.db"), dir.path().join("out"));
    let mut cmd = get(&db, &out, "http://origin.invalid/file");
    cmd.env("HTTP_PROXY", format!("http://{}", proxy.addr));
    let o = blocking(move || cmd.output().expect("run ndm")).await;
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(std::fs::read(out.join("file")).expect("output"), data);
    assert!(
        proxy
            .log()
            .iter()
            .all(|e| e.host.as_deref() == Some("origin.invalid")),
        "requests did not go through the proxy: {:?}",
        proxy.log()
    );
    assert!(!proxy.log().is_empty());
}

/// `NO_PROXY` wins over `HTTP_PROXY`: the proxy points at a closed port, yet
/// a download from an excluded host works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_proxy_bypasses_the_proxy() {
    let data = pattern(200_000, 52);
    let origin = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let dir = tempfile::tempdir().expect("tmp");
    let (db, out) = (dir.path().join("ndm.db"), dir.path().join("out"));
    let mut cmd = get(&db, &out, &origin.url("/file"));
    cmd.env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("NO_PROXY", "127.0.0.1,localhost");
    let o = blocking(move || cmd.output().expect("run ndm")).await;
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(std::fs::read(out.join("file")).expect("output"), data);
    assert!(
        origin
            .log()
            .iter()
            .all(|e| e.host.as_deref() == Some(&origin.addr.to_string())),
        "{:?}",
        origin.log()
    );
}

/// A second `ndm` cannot drive a database that another one is using, while
/// read-only commands keep working.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_process_is_refused_but_list_works() {
    let data = pattern(4 << 20, 53);
    let fx = Fixture::start(
        vec![data],
        Behavior {
            chunk_delay: Duration::from_millis(20),
            ..Behavior::default()
        },
    )
    .await;
    let dir = tempfile::tempdir().expect("tmp");
    let db = dir.path().join("ndm.db");
    let mut first = get(&db, &dir.path().join("out1"), &fx.url("/file"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn first");
    tokio::time::sleep(Duration::from_millis(800)).await;

    let (db2, url) = (db.clone(), fx.url("/file?second"));
    let out2 = dir.path().join("out2");
    let o = blocking(move || get(&db2, &out2, &url).output().expect("run second")).await;
    assert!(!o.status.success(), "{}", text(&o));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("another ndm process"),
        "{}",
        text(&o)
    );

    let db3 = db.clone();
    let o = blocking(move || {
        ndm()
            .arg("--db")
            .arg(db3)
            .arg("list")
            .output()
            .expect("list")
    })
    .await;
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("transferring"),
        "{}",
        text(&o)
    );

    // SIGKILL releases the lock immediately: the next process can take over.
    first.kill().expect("kill");
    first.wait().expect("wait");
    let db4 = db.clone();
    let o = blocking(move || {
        ndm()
            .arg("--db")
            .arg(db4)
            .arg("--no-cache")
            .arg("resume")
            .output()
            .expect("resume")
    })
    .await;
    assert!(o.status.success(), "{}", text(&o));
}
