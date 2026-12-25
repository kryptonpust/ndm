//! End-to-end tests with the real `ndm` binary and a real daemon process
//! (auto-started or spawned by the test) against the fixture HTTP server.
#![allow(missing_docs)]
// Unix sockets / `kill` are used directly here; the Windows transport is covered by ndm-proto.
#![cfg(unix)]

#[path = "../../ndm-engine/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::{Behavior, Fixture, pattern, sha256_hex};
use ndm_client::{Client, ClientConfig, JobView, Paths};
use ndm_types::{JobId, JobState};

/// A private NDM home plus every process started in it; dropping it stops them.
struct Home {
    dir: tempfile::TempDir,
    children: Vec<Child>,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("tmp"),
            children: Vec::new(),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn out(&self) -> PathBuf {
        self.path().join("out")
    }

    fn paths(&self) -> Paths {
        Paths::in_home(self.path())
    }

    /// `ndm --home <home> <fast test settings> ...`
    fn ndm(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ndm"));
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
        c.arg("--home")
            .arg(self.path())
            .arg("--no-cache")
            .arg("--checkpoint-interval-ms")
            .arg("40");
        c
    }

    /// Run `ndm <args>` to completion.
    async fn run(&self, args: &[&str]) -> Output {
        let mut c = self.ndm();
        c.args(args);
        blocking(move || c.output().expect("run ndm")).await
    }

    /// Start `ndm daemon` as a child of the test.
    fn spawn_daemon(&mut self) -> usize {
        let child = self
            .ndm()
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon");
        self.children.push(child);
        self.children.len() - 1
    }

    async fn client(&self) -> Client {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match Client::connect(ClientConfig::new(&self.paths())).await {
                Ok(c) => return c,
                Err(e) if Instant::now() < deadline => {
                    assert!(
                        e.is_not_running() || matches!(e, ndm_client::ClientError::Token(_)),
                        "{e}"
                    );
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                Err(e) => panic!("daemon did not come up: {e}"),
            }
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // Ask politely (covers an auto-started daemon we hold no handle to), then kill.
        let _ = self
            .ndm()
            .args(["daemon", "stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.expect("join")
}

fn text(o: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        o.status,
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn signal(name: &str, pid: u32) {
    let ok = Command::new("kill")
        .arg(format!("-{name}"))
        .arg(pid.to_string())
        .status()
        .expect("kill")
        .success();
    assert!(ok, "kill -{name} {pid}");
}

async fn wait_for<T>(what: &str, secs: u64, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn job(client: &Client, id: JobId) -> JobView {
    client.get_job(id).await.expect("get job")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_commands_work_through_an_autostarted_daemon() {
    let data = pattern(600_000, 91);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let home = Home::new();
    let out = home.out();
    let (url, out_s) = (fx.url("/file"), out.to_string_lossy().into_owned());

    // No daemon yet: `get` starts one, downloads, and prints the usual summary.
    assert!(!home.paths().endpoint.exists());
    let o = home
        .run(&["get", &url, "-o", &out_s, "-c", "2", "--hash"])
        .await;
    assert!(o.status.success(), "{}", text(&o));
    assert!(stdout(&o).contains(&sha256_hex(&data)), "{}", text(&o));
    assert_eq!(std::fs::read(out.join("file")).expect("file"), data);
    assert!(
        home.paths().endpoint.exists(),
        "the daemon is still running"
    );

    let o = home.run(&["list"]).await;
    assert!(
        o.status.success() && stdout(&o).contains("done"),
        "{}",
        text(&o)
    );
    let o = home.run(&["status"]).await;
    assert!(
        stdout(&o).contains("daemon  ndm") && stdout(&o).contains("1 done"),
        "{}",
        text(&o)
    );
    let id: String = stdout(&home.run(&["list"]).await)
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().next())
        .expect("job id")
        .to_owned();
    let o = home.run(&["status", &id]).await;
    assert!(stdout(&o).contains(&sha256_hex(&data)), "{}", text(&o));

    // Asking again is idempotent and fetches nothing.
    let gets = fx.get_requests().len();
    let o = home.run(&["get", &url, "-o", &out_s, "-c", "2"]).await;
    assert!(stdout(&o).contains("already downloaded"), "{}", text(&o));
    assert_eq!(fx.get_requests().len(), gets);

    // Finished jobs cannot be paused or cancelled; the error is readable.
    for cmd in ["pause", "cancel"] {
        let o = home.run(&[cmd, &id]).await;
        assert!(!o.status.success());
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("cannot be"),
            "{}",
            text(&o)
        );
    }

    // `daemon status` and `daemon stop`.
    let o = home.run(&["daemon", "status"]).await;
    assert!(stdout(&o).contains("daemon: running"), "{}", text(&o));
    let o = home.run(&["daemon", "stop"]).await;
    assert!(
        o.status.success() && stdout(&o).contains("stopped"),
        "{}",
        text(&o)
    );
    assert!(
        !home.paths().endpoint.exists(),
        "socket removed on shutdown"
    );
    let o = home.run(&["status"]).await;
    assert!(
        !o.status.success() && stdout(&o).contains("not running"),
        "{}",
        text(&o)
    );
    // Stopping again is fine.
    assert!(home.run(&["daemon", "stop"]).await.status.success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_mid_download_then_restart_resumes_and_verifies() {
    let data = pattern(4 << 20, 92);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            // Seconds, not a moment: a busy machine must still catch it half-way.
            chunk_delay: Duration::from_millis(50),
            ..Behavior::default()
        },
    )
    .await;
    let mut home = Home::new();
    let out_s = home.out().to_string_lossy().into_owned();
    let first = home.spawn_daemon();
    let client = home.client().await;

    // Submit through the CLI, with the expected digest so completion implies verification.
    let o = home
        .run(&[
            "get",
            &fx.url("/file"),
            "-o",
            &out_s,
            "-c",
            "2",
            "--no-wait",
            "--sha256",
            &sha256_hex(&data),
        ])
        .await;
    assert!(o.status.success(), "{}", text(&o));
    let id: JobId = stdout(&o).trim().parse().expect("job id on stdout");
    let before = wait_for("some progress", 20, async || {
        let v = job(&client, id).await;
        (v.progress.bytes_done > 300_000).then_some(v.progress.bytes_done)
    })
    .await;
    assert!(
        before < data.len() as u64,
        "the download must still be running"
    );

    // SIGTERM: a clean exit with the progress checkpointed and the job re-queued.
    signal("TERM", home.children[first].id());
    let status = wait_for("daemon exit", 20, async || {
        home.children[first].try_wait().expect("try_wait")
    })
    .await;
    assert!(status.success(), "daemon exit status {status:?}");
    assert!(!home.paths().endpoint.exists(), "socket removed");
    let part: Vec<_> = std::fs::read_dir(home.out())
        .expect("out dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        part.iter().any(|n| n.ends_with(".part")),
        "partial file kept: {part:?}"
    );

    // Restart: the job continues from the checkpoint and finishes verified.
    home.spawn_daemon();
    let client = home.client().await;
    let done = wait_for("the job to finish", 30, async || {
        let v = job(&client, id).await;
        (v.state == JobState::Done).then_some(v)
    })
    .await;
    let receipt = done.receipt.expect("receipt");
    assert_eq!(
        receipt.verified,
        Some(true),
        "the expected digest was checked"
    );
    assert_eq!(receipt.sha256, sha256_hex(&data));
    assert!(
        receipt.bytes_downloaded < data.len() as u64,
        "resumed, not restarted: fetched {} of {}",
        receipt.bytes_downloaded,
        data.len()
    );
    assert_eq!(std::fs::read(home.out().join("file")).expect("file"), data);
    let leftovers: Vec<_> = std::fs::read_dir(home.out()).expect("out").collect();
    assert_eq!(leftovers.len(), 1, "no part files remain");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ctrl_c_pauses_the_followed_job_and_resume_finishes_it() {
    let data = pattern(3 << 20, 93);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            // Seconds, not a moment: a busy machine must still catch it half-way.
            chunk_delay: Duration::from_millis(50),
            ..Behavior::default()
        },
    )
    .await;
    let home = Home::new();
    let out_s = home.out().to_string_lossy().into_owned();
    let mut cmd = home.ndm();
    cmd.args(["get", &fx.url("/file"), "-o", &out_s, "-c", "2"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut get = cmd.spawn().expect("spawn get");
    let client = home.client().await;
    let id = wait_for("the job", 20, async || {
        client.list_jobs().await.ok()?.jobs.first().map(|j| j.id)
    })
    .await;
    wait_for("progress", 20, async || {
        (job(&client, id).await.progress.bytes_done > 200_000).then_some(())
    })
    .await;
    signal("INT", get.id());
    let code = blocking(move || get.wait().expect("wait").code()).await;
    assert_eq!(code, Some(130));
    assert_eq!(job(&client, id).await.state, JobState::Paused);

    let o = home.run(&["resume", &id.to_string()[..8]]).await;
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(std::fs::read(home.out().join("file")).expect("file"), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn helpers_are_switched_on_and_off_for_a_paused_download() {
    let data = pattern(4 << 20, 97);
    let fx = Fixture::start(
        vec![data],
        Behavior {
            chunk_delay: Duration::from_millis(50),
            ..Behavior::default()
        },
    )
    .await;
    let mut home = Home::new();
    let out_s = home.out().to_string_lossy().into_owned();
    home.spawn_daemon();
    let client = home.client().await;
    let url = fx.url("/file");
    let o = home.run(&["get", &url, "-o", &out_s, "--no-wait"]).await;
    assert!(o.status.success(), "{}", text(&o));
    let id: JobId = stdout(&o).trim().parse().expect("job id on stdout");
    wait_for("some progress", 20, async || {
        (job(&client, id).await.progress.bytes_done > 0).then_some(())
    })
    .await;
    let o = home.run(&["pause", &id.to_string()]).await;
    assert!(o.status.success(), "{}", text(&o));
    let short: String = id.to_string().chars().take(8).collect();

    // By prefix, as `ndm pause` takes it.
    let full = id.to_string();
    let o = home.run(&["helpers", &full[..20], "--all"]).await;
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        stdout(&o),
        format!("{short}  all your devices may help with it\n")
    );
    let v = job(&client, id).await;
    assert_eq!(v.state, JobState::Paused, "only stored");
    assert_eq!(v.request.policy.together, Some(Default::default()));
    let o = home.run(&["status", &full]).await;
    assert!(
        stdout(&o).contains("helpers all your devices"),
        "{}",
        text(&o)
    );

    let o = home.run(&["helpers", &full, "--none"]).await;
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        stdout(&o),
        format!("{short}  only this device downloads it from now on\n")
    );
    assert_eq!(job(&client, id).await.request.policy.together, None);
    let o = home.run(&["status", &full]).await;
    assert!(!stdout(&o).contains("helpers "), "{}", text(&o));

    // A device nobody has, no choice, and two choices are refused.
    for args in [&["--with", "nobody"][..], &[], &["--all", "--none"]] {
        let mut all = vec!["helpers", full.as_str()];
        all.extend(args);
        let o = home.run(&all).await;
        assert!(!o.status.success(), "{args:?} {}", text(&o));
    }
    assert_eq!(job(&client, id).await.request.policy.together, None);
}
