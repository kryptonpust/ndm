//! `ndm get --at/--unmetered/--on-power`, `ndm schedule`, `ndm watch` and
//! `ndm start-now` with the real binary and a real daemon process. The daemon
//! reads "metered" and "on battery" from a file the test edits
//! (`NDM_TEST_CONDITIONS_FILE`, see `ndm_daemon`).
#![allow(missing_docs, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "../../ndm-engine/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::{Behavior, Fixture, pattern, sha256_hex};
use ndm_automation::TimeZone;
use ndm_automation::jiff::Timestamp;

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        let h = Self {
            dir: tempfile::tempdir().expect("tmp"),
        };
        h.conditions("metered=false\non_battery=false\n");
        h
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn out(&self) -> PathBuf {
        self.path().join("out")
    }

    fn conditions(&self, text: &str) {
        std::fs::write(self.path().join("conditions"), text).expect("conditions file");
    }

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
        c.env("NDM_TEST_CONDITIONS_FILE", self.path().join("conditions"))
            .env("NDM_TEST_AUTOMATION_TICK_MS", "80")
            .env("NDM_TEST_WATCH_SETTLE_MS", "80")
            .arg("--home")
            .arg(self.path())
            .arg("--no-cache")
            .arg("--torrent-net")
            .arg("off");
        c
    }

    async fn run(&self, args: &[&str]) -> Output {
        let mut c = self.ndm();
        c.args(args);
        tokio::task::spawn_blocking(move || c.output().expect("run ndm"))
            .await
            .expect("join")
    }

    /// `ndm get URL -o out ARGS...`, returning the job's short id.
    async fn get_waiting(&self, url: &str, extra: &[&str]) -> (String, Output) {
        let out = self.out();
        let mut args = vec!["get", url, "-o", out.to_str().unwrap()];
        args.extend_from_slice(extra);
        let o = self.run(&args).await;
        assert!(o.status.success(), "{}", text(&o));
        let first = stdout(&o);
        let id = first
            .split_whitespace()
            .next()
            .expect("an id first")
            .to_owned();
        (id, o)
    }

    async fn list(&self) -> String {
        stdout(&self.run(&["list"]).await)
    }

    async fn wait_listed(&self, id: &str, state: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let l = self.list().await;
            if l.lines().any(|x| x.starts_with(id) && x.contains(state)) {
                return;
            }
            assert!(Instant::now() < deadline, "{id} never became {state}:\n{l}");
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = self
            .ndm()
            .args(["daemon", "stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conditions_wait_start_by_themselves_and_start_now_overrides() {
    let data = pattern(100_000, 95);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let home = Home::new();
    home.conditions("metered=true\non_battery=true\n");

    // `ndm get` returns once the job waits, and says why in words.
    let (net, o) = home
        .get_waiting(&fx.url("/file?net"), &["--unmetered"])
        .await;
    assert!(
        stdout(&o).contains("waiting for an unmetered network"),
        "{}",
        text(&o)
    );
    let (power, o) = home
        .get_waiting(&fx.url("/file?power"), &["--on-power"])
        .await;
    assert!(stdout(&o).contains("waiting for power"), "{}", text(&o));

    let o = home.run(&["status", &net]).await;
    let s = stdout(&o);
    assert!(
        s.contains("why     waiting for an unmetered network")
            && s.contains("only    on an unmetered network"),
        "{}",
        text(&o)
    );

    // Bulk resume leaves waits for conditions alone.
    let o = home.run(&["resume"]).await;
    assert!(stdout(&o).contains("nothing to resume"), "{}", text(&o));

    // Start now: the power job runs although the computer is on battery.
    let o = home.run(&["start-now", &power]).await;
    assert!(o.status.success(), "{}", text(&o));
    home.wait_listed(&power, "done").await;
    assert!(
        home.list()
            .await
            .lines()
            .any(|l| l.starts_with(&net) && l.contains("waiting")),
        "the other job keeps waiting"
    );

    // The network clears: the other job starts by itself.
    home.conditions("metered=false\non_battery=true\n");
    home.wait_listed(&net, "done").await;
    let got: Vec<_> = std::fs::read_dir(home.out())
        .unwrap()
        .map(|e| std::fs::read(e.unwrap().path()).unwrap())
        .collect();
    assert!(got.iter().all(|d| sha256_hex(d) == sha256_hex(&data)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn get_at_a_time_waits_until_then() {
    let fx = Fixture::start(vec![pattern(50_000, 96)], Behavior::default()).await;
    let home = Home::new();
    let tz = TimeZone::system();
    let later = tz.to_datetime(Timestamp::now()).date().at(12, 0, 0, 0);
    // A moment a day ahead, in the local time the CLI reads.
    let tomorrow = later
        .checked_add(ndm_automation::jiff::Span::new().days(1))
        .expect("date");
    let at = tomorrow.strftime("%Y-%m-%d %H:%M").to_string();

    let (id, o) = home.get_waiting(&fx.url("/file?at"), &["--at", &at]).await;
    assert!(stdout(&o).contains("starts tomorrow 12:00"), "{}", text(&o));
    let o = home.run(&["status", &id]).await;
    assert!(
        stdout(&o).contains("start   tomorrow 12:00"),
        "{}",
        text(&o)
    );
    // A bad time is refused before anything is submitted.
    let o = home
        .run(&["get", &fx.url("/file?x"), "--at", "soonish"])
        .await;
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("not a time"),
        "{}",
        text(&o)
    );
    let o = home.run(&["start-now", &id]).await;
    assert!(o.status.success(), "{}", text(&o));
    home.wait_listed(&id, "done").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn schedule_windows_and_defaults_round_trip() {
    let home = Home::new();
    let o = home
        .run(&[
            "schedule", "add", "--days", "weekdays", "--from", "01:00", "--to", "07:00", "--cap",
            "500K",
        ])
        .await;
    assert!(
        stdout(&o).contains("added window 1: mon,tue,wed,thu,fri 01:00-07:00"),
        "{}",
        text(&o)
    );
    let o = home.run(&["schedule", "list"]).await;
    let s = stdout(&o);
    assert!(
        s.contains("mon,tue,wed,thu,fri 01:00-07:00") && s.contains("cap "),
        "{}",
        text(&o)
    );
    assert!(s.contains("the window is "), "{}", text(&o));
    // Bad input is refused with a reason.
    let o = home
        .run(&[
            "schedule", "add", "--days", "funday", "--from", "01:00", "--to", "02:00",
        ])
        .await;
    assert!(!o.status.success());
    let o = home
        .run(&["schedule", "defaults", "--unmetered", "on"])
        .await;
    assert!(
        stdout(&o).contains("unmetered network: yes"),
        "{}",
        text(&o)
    );
    let o = home.run(&["schedule", "list"]).await;
    assert!(
        stdout(&o).contains("new downloads wait for: an unmetered network"),
        "{}",
        text(&o)
    );
    let o = home.run(&["schedule", "rm", "1"]).await;
    assert!(o.status.success(), "{}", text(&o));
    let o = home.run(&["schedule", "list"]).await;
    assert!(stdout(&o).contains("no download window"), "{}", text(&o));
    let o = home.run(&["schedule", "rm", "1"]).await;
    assert!(!o.status.success(), "removing it twice is an error");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn watch_folders_add_list_process_and_remove() {
    let data = pattern(70_000, 97);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let home = Home::new();
    let watched = tempfile::tempdir().expect("tmp");
    let dest = home.out();
    let wdir = watched.path().to_str().unwrap();

    let o = home
        .run(&["watch", "add", wdir, "--dest", dest.to_str().unwrap()])
        .await;
    assert!(stdout(&o).contains("watching"), "{}", text(&o));
    let o = home.run(&["watch", "list"]).await;
    assert!(
        stdout(&o).contains(wdir) && stdout(&o).contains("(done: done)"),
        "{}",
        text(&o)
    );
    // Twice is an error.
    assert!(!home.run(&["watch", "add", wdir]).await.status.success());

    std::fs::write(
        watched.path().join("one.url"),
        format!("[InternetShortcut]\nURL={}\n", fx.url("/file?w")),
    )
    .unwrap();
    let moved = watched.path().join("done/one.url");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !moved.exists() {
        assert!(Instant::now() < deadline, "file was not processed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let id = home
        .list()
        .await
        .lines()
        .nth(1)
        .expect("a job")
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();
    home.wait_listed(&id, "done").await;
    assert_eq!(std::fs::read(dest.join("file")).expect("file"), data);

    // Remove by path.
    let o = home.run(&["watch", "rm", wdir]).await;
    assert!(stdout(&o).contains("stopped watching"), "{}", text(&o));
    let o = home.run(&["watch", "list"]).await;
    assert!(stdout(&o).contains("no watched folders"), "{}", text(&o));
}
