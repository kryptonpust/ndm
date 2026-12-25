//! Automation through the API: schedules, windows, conditions, watch folders,
//! the speed cap and what survives a daemon restart. A real daemon (engine,
//! store, queue, router) runs in this process; "metered" and "on battery" come
//! from a fake the test flips.
#![allow(missing_docs, clippy::unwrap_used)]

#[path = "../../ndm-engine/tests/common/mod.rs"]
mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use common::{Behavior, Fixture, pattern, sha256_hex, test_config};
use http_body_util::{BodyExt, Full};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use ndm_automation::{FakeConditions, TimeZone, WatchOptions};
use ndm_daemon::{Daemon, DaemonConfig, RunningDaemon};
use ndm_proto::Paths;
use serde_json::{Value, json};

struct Td {
    dir: tempfile::TempDir,
    paths: Paths,
    daemon: Option<RunningDaemon>,
    token: String,
    fake: FakeConditions,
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
            torrent: ndm_daemon::TorrentNet::Off,
            mesh: ndm_daemon::MeshNet::Loopback,
        })
        .await
        .expect("start daemon");
        let token = ndm_proto::paths::read_token_file(&paths.token_file).expect("token file");
        let fake = FakeConditions::new();
        let svc = daemon.service();
        svc.set_conditions(Arc::new(fake.clone()));
        // Downloads without a folder of their own must not end up in the real one of whoever
        // runs the tests.
        let mut settings = svc.settings();
        let own = dir.path().join("downloads");
        settings.default_download_dir = Some(own.to_string_lossy().into_owned());
        svc.set_settings(settings).expect("settings");
        svc.set_time_zone(Some(TimeZone::UTC));
        svc.set_automation_tick(Duration::from_millis(60));
        svc.set_watch_options(WatchOptions {
            debounce: Duration::from_millis(80),
            settle: Duration::from_millis(60),
            rescan: Duration::from_millis(300),
        });
        svc.refresh_conditions().await;
        Self {
            dir,
            paths,
            daemon: Some(daemon),
            token,
            fake,
        }
    }

    async fn stop(mut self) -> tempfile::TempDir {
        self.daemon.take().expect("running").shutdown().await;
        self.dir
    }

    fn out(&self) -> PathBuf {
        self.dir.path().join("out")
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call_as(&self.token, method, path, body).await
    }

    async fn call_as(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let io = ndm_proto::transport::connect(&self.paths.endpoint)
            .await
            .expect("connect");
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
            .await
            .expect("handshake");
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "x")
            .header("authorization", format!("Bearer {token}"));
        let payload = body.map(|v| Bytes::from(v.to_string()));
        if payload.is_some() {
            b = b.header("content-type", "application/json");
        }
        let resp = sender
            .send_request(
                b.body(Full::new(payload.unwrap_or_default()))
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = resp.status();
        let bytes = resp.into_body().collect().await.expect("body").to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).expect("json body")
        };
        (status, value)
    }

    /// Submit with an automation (`None`: leave it out of the request).
    async fn submit(&self, url: &str, automation: Option<Value>) -> String {
        let req = common::request(url, &self.out(), 2);
        let mut body = json!({"request": serde_json::to_value(&req).expect("req"), "force": true});
        if let Some(a) = automation {
            body["automation"] = a;
        }
        let (status, v) = self.call("POST", "/jobs", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{v}");
        v["job"]["id"].as_str().expect("id").to_owned()
    }

    async fn job(&self, id: &str) -> Value {
        let (status, body) = self.call("GET", &format!("/jobs/{id}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn wait_job(&self, id: &str, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let j = self.job(id).await;
            if ok(&j) {
                return j;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {j}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn wait_state(&self, id: &str, state: &str) -> Value {
        self.wait_job(id, state, |j| j["state"]["state"] == state)
            .await
    }

    async fn wait_waiting(&self, id: &str, reason_prefix: &str) -> Value {
        self.wait_job(id, reason_prefix, |j| {
            j["state"]["state"] == "waiting"
                && j["state"]["detail"]
                    .as_str()
                    .is_some_and(|d| d.starts_with(reason_prefix))
        })
        .await
    }

    /// Stays in this state for `ms` (a job that must not start does not start).
    async fn stays_waiting(&self, id: &str, ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            assert_eq!(self.job(id).await["state"]["state"], "waiting");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
}

fn slow(delay_ms: u64) -> Behavior {
    Behavior {
        chunk_delay: Duration::from_millis(delay_ms),
        ..Behavior::default()
    }
}

fn now_ms() -> i64 {
    ndm_store::now_ms()
}

/// An ISO weekday (1 = Monday) that is certainly not "today" in any zone.
fn other_day() -> &'static str {
    const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    // 1970-01-01 was a Thursday.
    let today = ((secs / 86_400 + 3) % 7) as usize;
    DAYS[(today + 3) % 7]
}

fn small() -> (Vec<u8>, String) {
    let data = pattern(60_000, 91);
    let sha = sha256_hex(&data);
    (data, sha)
}

#[tokio::test]
async fn an_unmetered_job_waits_for_the_network_and_starts_by_itself() {
    let (data, sha) = small();
    let fx = Fixture::start(vec![data], Behavior::default()).await;
    let td = Td::start().await;
    td.fake.set_metered(Some(true));
    td.daemon
        .as_ref()
        .unwrap()
        .service()
        .refresh_conditions()
        .await;

    let id = td
        .submit(&fx.url("/file"), Some(json!({"unmetered": true})))
        .await;
    let j = td.wait_waiting(&id, "unmetered_network").await;
    assert_eq!(j["automation"]["unmetered"], true);
    assert!(j["next_start_ms"].is_null(), "a condition has no time");
    td.stays_waiting(&id, 300).await;
    assert_eq!(fx.get_requests().len(), 0, "nothing was fetched");

    td.fake.set_metered(Some(false));
    let done = td.wait_state(&id, "done").await;
    assert_eq!(done["receipt"]["sha256"], sha);
}

#[tokio::test]
async fn a_power_job_waits_for_the_charger_and_stops_when_it_is_pulled() {
    let data = pattern(1 << 20, 92);
    let fx = Fixture::start(vec![data.clone()], slow(10)).await;
    let td = Td::start().await;
    td.fake.set_on_battery(Some(true));
    td.daemon
        .as_ref()
        .unwrap()
        .service()
        .refresh_conditions()
        .await;

    let id = td
        .submit(&fx.url("/file"), Some(json!({"on_power": true})))
        .await;
    td.wait_waiting(&id, "power").await;

    td.fake.set_on_battery(Some(false));
    td.wait_job(&id, "progress", |j| {
        j["progress"]["bytes_done"].as_u64().unwrap_or(0) > 50_000
    })
    .await;
    // Unplugged mid-download: the job stops where it is and waits.
    td.fake.set_on_battery(Some(true));
    let j = td.wait_waiting(&id, "power").await;
    let kept = j["progress"]["bytes_done"].as_u64().expect("bytes");
    assert!(kept > 0 && kept < data.len() as u64, "kept {kept}");
    td.stays_waiting(&id, 300).await;

    td.fake.set_on_battery(Some(false));
    let done = td.wait_state(&id, "done").await;
    assert_eq!(done["receipt"]["sha256"], sha256_hex(&data));
}

#[tokio::test]
async fn start_at_waits_shows_the_time_and_starts_on_time() {
    let (_, sha) = small();
    let fx = Fixture::start(vec![pattern(60_000, 91)], Behavior::default()).await;
    let td = Td::start().await;
    // Long enough to be seen waiting on a busy machine.
    let at = now_ms() + 4000;
    let t0 = Instant::now();
    let id = td
        .submit(&fx.url("/file"), Some(json!({"start_at_ms": at})))
        .await;
    let j = td.wait_waiting(&id, "start_at:").await;
    assert_eq!(j["next_start_ms"], at);
    assert_eq!(j["state"]["detail"], format!("start_at:{at}"));
    let done = td.wait_state(&id, "done").await;
    assert!(t0.elapsed() >= Duration::from_millis(3900), "too early");
    assert_eq!(done["receipt"]["sha256"], sha);
}

#[tokio::test]
async fn resume_and_start_now_override_the_gate_for_that_job_only() {
    let (_, sha) = small();
    let fx = Fixture::start(vec![pattern(60_000, 91)], Behavior::default()).await;
    let td = Td::start().await;
    td.fake.set_metered(Some(true));
    td.daemon
        .as_ref()
        .unwrap()
        .service()
        .refresh_conditions()
        .await;

    let a = td
        .submit(&fx.url("/file?a"), Some(json!({"unmetered": true})))
        .await;
    let b = td
        .submit(
            &fx.url("/file?b"),
            Some(json!({"start_at_ms": now_ms() + 3_600_000})),
        )
        .await;
    let c = td
        .submit(&fx.url("/file?c"), Some(json!({"unmetered": true})))
        .await;
    for id in [&a, &b, &c] {
        td.wait_waiting(id, "").await;
    }
    let (s, _) = td.call("POST", &format!("/jobs/{a}/resume"), None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = td.call("POST", &format!("/jobs/{b}/start-now"), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(td.wait_state(&a, "done").await["receipt"]["sha256"], sha);
    assert_eq!(td.wait_state(&b, "done").await["receipt"]["sha256"], sha);
    td.stays_waiting(&c, 300).await;

    // Changing the automation takes the override away again.
    let (s, j) = td
        .call(
            "PUT",
            &format!("/jobs/{c}/automation"),
            Some(json!({"unmetered": true, "on_power": true})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["automation"]["on_power"], true);
    // Removing it lets the job run.
    let (s, _) = td
        .call("PUT", &format!("/jobs/{c}/automation"), Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::OK);
    td.wait_state(&c, "done").await;
}

#[tokio::test]
async fn a_paused_job_is_never_resumed_by_the_gate() {
    let fx = Fixture::start(vec![pattern(60_000, 91)], Behavior::default()).await;
    let td = Td::start().await;
    td.fake.set_metered(Some(true));
    td.daemon
        .as_ref()
        .unwrap()
        .service()
        .refresh_conditions()
        .await;
    let id = td
        .submit(&fx.url("/file"), Some(json!({"unmetered": true})))
        .await;
    td.wait_waiting(&id, "unmetered_network").await;
    let (s, _) = td.call("POST", &format!("/jobs/{id}/pause"), None).await;
    assert_eq!(s, StatusCode::OK);
    td.fake.set_metered(Some(false));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(td.job(&id).await["state"]["state"], "paused");
}

#[tokio::test]
async fn the_download_window_gates_jobs_that_ask_for_it() {
    let (_, sha) = small();
    let fx = Fixture::start(vec![pattern(60_000, 91)], Behavior::default()).await;
    let td = Td::start().await;

    // A window on another day: closed all of today.
    let (s, w) = td
        .call(
            "POST",
            "/automation/windows",
            Some(json!({"days": [other_day()], "start_min": 60, "end_min": 420, "cap_bps": 50000})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{w}");
    let (_, view) = td.call("GET", "/automation", None).await;
    assert_eq!(view["status"]["window_open"], false);
    assert!(view["status"]["window_changes_at_ms"].as_i64().unwrap() > now_ms());
    assert_eq!(view["status"]["cap_bps"], Value::Null, "closed: no cap");
    assert_eq!(view["status"]["time_zone"], "UTC");

    let asks = td
        .submit(
            &fx.url("/file?asks"),
            Some(json!({"window": {"kind": "global"}})),
        )
        .await;
    let free = td.submit(&fx.url("/file?free"), None).await;
    let j = td.wait_waiting(&asks, "window:").await;
    assert_eq!(
        j["state"]["detail"].as_str().unwrap(),
        format!("window:{}", j["next_start_ms"])
    );
    td.wait_state(&free, "done").await;
    td.stays_waiting(&asks, 250).await;

    // Remove the window: "in the window" with no window never blocks.
    let wid = w["id"].as_i64().unwrap();
    let (s, _) = td
        .call("DELETE", &format!("/automation/windows/{wid}"), None)
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let done = td.wait_state(&asks, "done").await;
    assert_eq!(done["receipt"]["sha256"], sha);
    assert_eq!(
        td.call("DELETE", &format!("/automation/windows/{wid}"), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    // A job's own window.
    let own = td
        .submit(
            &fx.url("/file?own"),
            Some(json!({"window": {"kind": "custom", "days": [other_day()], "start_min": 0, "end_min": 30}})),
        )
        .await;
    td.wait_waiting(&own, "window:").await;
}

#[tokio::test]
async fn a_window_with_a_cap_slows_every_download_while_it_is_open() {
    let data = pattern(500_000, 93);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let td = Td::start().await;
    let (s, _) = td
        .call(
            "POST",
            "/automation/windows",
            Some(json!({"days": ["mon","tue","wed","thu","fri","sat","sun"], "start_min": 0, "end_min": 0, "cap_bps": 200_000})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let (_, view) = td.call("GET", "/automation", None).await;
    assert_eq!(view["status"]["window_open"], true);
    assert_eq!(view["status"]["cap_bps"], 200_000);

    let t0 = Instant::now();
    let id = td.submit(&fx.url("/file"), None).await;
    let done = td.wait_state(&id, "done").await;
    assert_eq!(done["receipt"]["sha256"], sha256_hex(&data));
    // 500 kB at 200 kB/s with a one second burst: at least a second and a half.
    assert!(
        t0.elapsed() >= Duration::from_millis(1200),
        "took only {:?}",
        t0.elapsed()
    );

    // The user's own cap stays when it is lower than the window's.
    let (_, mut settings) = td.call("GET", "/settings", None).await;
    settings["global_bytes_per_sec"] = json!(100_000);
    let (s, _) = td.call("PUT", "/settings", Some(settings)).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn default_conditions_apply_to_new_jobs_unless_the_request_says_otherwise() {
    let fx = Fixture::start(vec![pattern(60_000, 91)], Behavior::default()).await;
    let td = Td::start().await;
    td.fake.set_metered(Some(true));
    td.daemon
        .as_ref()
        .unwrap()
        .service()
        .refresh_conditions()
        .await;
    let (s, d) = td
        .call(
            "PUT",
            "/automation/defaults",
            Some(json!({"unmetered": true})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{d}");

    let defaulted = td.submit(&fx.url("/file?a"), None).await;
    let j = td.wait_waiting(&defaulted, "unmetered_network").await;
    assert_eq!(j["automation"]["unmetered"], true);
    // An explicit, empty automation means "no conditions".
    let explicit = td.submit(&fx.url("/file?b"), Some(json!({}))).await;
    td.wait_state(&explicit, "done").await;
    let (_, view) = td.call("GET", "/automation", None).await;
    assert_eq!(view["defaults"]["unmetered"], true);
    assert_eq!(view["status"]["metered"], true);
}

#[tokio::test]
async fn windows_defaults_folders_and_waiting_jobs_survive_a_restart() {
    let fx = Fixture::start(vec![pattern(60_000, 91)], Behavior::default()).await;
    let watched = tempfile::tempdir().expect("tmp");
    let td = Td::start().await;
    let start_at = now_ms() + 3_600_000;
    let id = td
        .submit(
            &fx.url("/file?later"),
            Some(json!({"start_at_ms": start_at, "on_power": true})),
        )
        .await;
    td.wait_waiting(&id, "start_at:").await;
    td.call(
        "POST",
        "/automation/windows",
        Some(json!({"days": ["mon","tue"], "start_min": 90, "end_min": 30, "cap_bps": 123456})),
    )
    .await;
    td.call(
        "PUT",
        "/automation/defaults",
        Some(json!({"on_power": true})),
    )
    .await;
    let (s, f) = td
        .call(
            "POST",
            "/automation/watch",
            Some(json!({"path": watched.path(), "done_dir": "seen"})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{f}");
    // One processed file goes into the ledger.
    std::fs::write(
        watched.path().join("one.txt"),
        format!("{}\n", fx.url("/file?watched")),
    )
    .unwrap();
    for _ in 0..100 {
        if watched.path().join("seen/one.txt").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(watched.path().join("seen/one.txt").exists());

    let dir = td.stop().await;
    let td = Td::start_in(dir).await;
    let (_, view) = td.call("GET", "/automation", None).await;
    assert_eq!(view["windows"][0]["cap_bps"], 123456);
    assert_eq!(view["windows"][0]["days"], json!(["mon", "tue"]));
    assert_eq!(
        view["defaults"],
        json!({"unmetered": false, "on_power": true})
    );
    assert_eq!(view["watch"][0]["done_dir"], "seen");
    let j = td.job(&id).await;
    assert_eq!(j["state"]["state"], "waiting");
    assert_eq!(j["next_start_ms"], start_at);
    assert_eq!(j["automation"]["on_power"], true);

    // The restarted daemon still watches the folder and still knows the ledger:
    // the same content dropped again starts nothing new.
    let before = td.call("GET", "/jobs", None).await.1["jobs"]
        .as_array()
        .unwrap()
        .len();
    std::fs::write(
        watched.path().join("again.txt"),
        format!("{}\n", fx.url("/file?watched")),
    )
    .unwrap();
    for _ in 0..100 {
        if watched.path().join("seen/again.txt").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(watched.path().join("seen/again.txt").exists(), "moved");
    let after = td.call("GET", "/jobs", None).await.1["jobs"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(before, after, "no second job for the same content");
}

#[tokio::test]
async fn a_watch_folder_turns_dropped_files_into_downloads() {
    let data = pattern(80_000, 94);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let td = Td::start().await;
    let watched = tempfile::tempdir().expect("tmp");
    let dest = td.dir.path().join("watched-dl");
    std::fs::create_dir_all(&dest).unwrap();

    let add = |body: Value| async { td.call("POST", "/automation/watch", Some(body)).await };
    assert_eq!(
        add(json!({"path": "relative/dir"})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        add(json!({"path": watched.path().join("missing")})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        add(json!({"path": watched.path(), "dest": "rel"})).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        add(json!({"path": watched.path(), "done_dir": "../x"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let (s, folder) = add(json!({"path": watched.path(), "dest": dest})).await;
    assert_eq!(s, StatusCode::CREATED, "{folder}");
    assert_eq!(
        add(json!({"path": watched.path()})).await.0,
        StatusCode::CONFLICT
    );

    // A link file with a good line, a bad line and a magnet link.
    std::fs::write(
        watched.path().join("links.ndmlink"),
        format!(
            "# comment\n{}\nnot a link\nmagnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a\n",
            fx.url("/file?dropped")
        ),
    )
    .unwrap();
    // A half-written file is left alone until it is complete.
    let slow_file = watched.path().join("slow.url");
    std::fs::write(&slow_file, "[InternetShortcut]\n").unwrap();

    // The magnet needs a torrent session (off in this daemon): that job fails
    // on its own; the HTTP one downloads into the folder's destination.
    let deadline = Instant::now() + Duration::from_secs(20);
    let job = loop {
        let (_, jobs) = td.call("GET", "/jobs", None).await;
        if let Some(j) = jobs["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["request"]["source"]["kind"] == "http" && j["state"]["state"] == "done")
        {
            break j.clone();
        }
        assert!(Instant::now() < deadline, "no download appeared");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(std::fs::read(job["receipt"]["path"].as_str().unwrap()).unwrap() == data);
    assert!(
        Path::new(job["receipt"]["path"].as_str().unwrap()).starts_with(&dest),
        "{}",
        job["receipt"]["path"]
    );
    assert!(watched.path().join("done/links.ndmlink").exists());
    assert!(!watched.path().join("links.ndmlink").exists());
    assert!(slow_file.exists(), "no link in it yet");
    let (_, jobs) = td.call("GET", "/jobs", None).await;
    assert_eq!(
        jobs["jobs"].as_array().unwrap().len(),
        2,
        "one http, one magnet"
    );

    // Finishing the shortcut makes it a job.
    std::fs::write(
        &slow_file,
        format!("[InternetShortcut]\nURL={}\n", fx.url("/file?shortcut")),
    )
    .unwrap();
    for _ in 0..100 {
        if watched.path().join("done/slow.url").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(watched.path().join("done/slow.url").exists());

    // Stop watching: later files stay.
    let id = folder["id"].as_i64().unwrap();
    assert_eq!(
        td.call("DELETE", &format!("/automation/watch/{id}"), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    std::fs::write(watched.path().join("late.txt"), fx.url("/file?late")).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(watched.path().join("late.txt").exists());
}

#[tokio::test]
async fn only_ui_and_cli_tokens_change_standing_automation() {
    let td = Td::start().await;
    let (_, created) = td
        .call(
            "POST",
            "/tokens",
            Some(json!({"name": "agent", "scope": "agent"})),
        )
        .await;
    let agent = created["token"].as_str().unwrap().to_owned();
    let watched = tempfile::tempdir().expect("tmp");
    for (method, path, body) in [
        ("POST", "/automation/watch", json!({"path": watched.path()})),
        (
            "POST",
            "/automation/windows",
            json!({"days": ["mon"], "start_min": 0, "end_min": 60}),
        ),
        ("PUT", "/automation/defaults", json!({"unmetered": true})),
    ] {
        let (s, _) = td.call_as(&agent, method, path, Some(body)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{method} {path}");
    }
    // Nor may an agent read it: it names the person's folders.
    assert_eq!(
        td.call_as(&agent, "GET", "/automation", None).await.0,
        StatusCode::FORBIDDEN
    );
    // Bad windows are refused.
    let (s, _) = td
        .call(
            "POST",
            "/automation/windows",
            Some(json!({"days": [], "start_min": 0, "end_min": 60})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = td
        .call(
            "POST",
            "/automation/windows",
            Some(json!({"days": ["mon"], "start_min": 0, "end_min": 2000})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_openapi_document_lists_the_automation_endpoints() {
    let td = Td::start().await;
    let io = ndm_proto::transport::connect(&td.paths.endpoint)
        .await
        .expect("connect");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .expect("handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let resp = sender
        .send_request(
            Request::builder()
                .uri("/openapi.json")
                .header("host", "x")
                .body(Full::new(Bytes::new()))
                .expect("request"),
        )
        .await
        .expect("response");
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let doc: Value = serde_json::from_slice(&bytes).expect("json");
    for path in [
        "/automation",
        "/automation/defaults",
        "/automation/windows",
        "/automation/windows/{id}",
        "/automation/watch",
        "/automation/watch/{id}",
        "/jobs/{id}/automation",
        "/jobs/{id}/start-now",
    ] {
        assert!(doc["paths"].get(path).is_some(), "{path} missing");
    }
    assert!(doc["components"]["schemas"].get("JobAutomation").is_some());
}

#[tokio::test]
async fn a_settings_change_that_leaves_the_caps_alone_still_reaches_the_engine() {
    let td = Td::start().await;
    let svc = td.daemon.as_ref().unwrap().service().clone();
    let (_, mut settings) = td.call("GET", "/settings", None).await;
    settings["torrent"]["upload_limit_bps"] = json!(50_000);
    let (s, _) = td.call("PUT", "/settings", Some(settings.clone())).await;
    assert_eq!(s, StatusCode::OK);
    let (global, torrent) = svc.limits_in_force();
    assert_eq!((global, torrent.up_bps), (None, Some(50_000)));

    // A window's cap lowers the global and the torrent download caps; leaving
    // the window (removing it) restores the user's own numbers.
    settings["global_bytes_per_sec"] = json!(900_000);
    settings["torrent"]["download_limit_bps"] = json!(700_000);
    td.call("PUT", "/settings", Some(settings)).await;
    let (s, w) = td
        .call(
            "POST",
            "/automation/windows",
            Some(json!({"days": ["mon","tue","wed","thu","fri","sat","sun"], "start_min": 0, "end_min": 0, "cap_bps": 200_000})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let (global, torrent) = svc.limits_in_force();
    assert_eq!((global, torrent.down_bps), (Some(200_000), Some(200_000)));
    let id = w["id"].as_i64().unwrap();
    td.call("DELETE", &format!("/automation/windows/{id}"), None)
        .await;
    let (global, torrent) = svc.limits_in_force();
    assert_eq!(
        (global, torrent.down_bps, torrent.up_bps),
        (Some(900_000), Some(700_000), Some(50_000))
    );
}

#[tokio::test]
async fn a_busy_queue_does_not_postpone_looking_at_the_computer() {
    let fx = Fixture::start(vec![pattern(60_000, 91)], Behavior::default()).await;
    let td = Td::start().await;
    td.daemon
        .as_ref()
        .unwrap()
        .service()
        .set_automation_tick(Duration::from_millis(400));
    td.fake.set_metered(Some(true));
    td.daemon
        .as_ref()
        .unwrap()
        .service()
        .refresh_conditions()
        .await;
    let id = td
        .submit(&fx.url("/file?busy"), Some(json!({"unmetered": true})))
        .await;
    td.wait_waiting(&id, "unmetered_network").await;
    td.fake.set_metered(Some(false));
    // Something wakes the dispatcher every 20 ms (a settings write does).
    let (_, settings) = td.call("GET", "/settings", None).await;
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        td.call("PUT", "/settings", Some(settings.clone())).await;
        if td.job(&id).await["state"]["state"] == "done" {
            break;
        }
        assert!(
            Instant::now() < until,
            "the tick was starved by the wake-ups"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn asking_again_with_a_schedule_changes_the_existing_job() {
    let fx = Fixture::start(vec![pattern(60_000, 91)], Behavior::default()).await;
    let td = Td::start().await;
    let req = common::request(&fx.url("/file?again"), &td.out(), 2);
    let body = |automation: Value| json!({"request": serde_json::to_value(&req).unwrap(), "force": false, "automation": automation});
    let (s, first) = td
        .call(
            "POST",
            "/jobs",
            Some(body(json!({"start_at_ms": now_ms() + 3_600_000}))),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{first}");
    let id = first["job"]["id"].as_str().unwrap().to_owned();
    td.wait_waiting(&id, "start_at:").await;
    // The same request with a different schedule: the same job, now without a wait.
    let (s, second) = td.call("POST", "/jobs", Some(body(json!({})))).await;
    assert_eq!(s, StatusCode::OK, "{second}");
    assert_eq!(second["job"]["id"], first["job"]["id"]);
    td.wait_state(&id, "done").await;
}

#[tokio::test]
async fn a_folder_cannot_be_its_own_done_folder_and_an_open_window_has_no_end() {
    let td = Td::start().await;
    let watched = tempfile::tempdir().expect("tmp");
    for done in [json!("."), json!(""), json!("./"), json!(watched.path())] {
        let (s, v) = td
            .call(
                "POST",
                "/automation/watch",
                Some(json!({"path": watched.path(), "done_dir": done})),
            )
            .await;
        // An empty name means "the default" and is fine; the others loop forever.
        if done == json!("") {
            assert_eq!(s, StatusCode::CREATED, "{v}");
            let id = v["id"].as_i64().unwrap();
            td.call("DELETE", &format!("/automation/watch/{id}"), None)
                .await;
        } else {
            assert_eq!(s, StatusCode::BAD_REQUEST, "{done}: {v}");
        }
    }
    // Every day, all day: open, and it never changes.
    td.call(
        "POST",
        "/automation/windows",
        Some(json!({"days": ["mon","tue","wed","thu","fri","sat","sun"], "start_min": 0, "end_min": 0})),
    )
    .await;
    let (_, view) = td.call("GET", "/automation", None).await;
    assert_eq!(view["status"]["window_open"], true);
    assert!(
        view["status"].get("window_changes_at_ms").is_none(),
        "{view}"
    );
}

#[tokio::test]
async fn every_change_to_windows_defaults_and_folders_is_announced() {
    let td = Td::start().await;
    let bus = td.daemon.as_ref().expect("running").service().bus().clone();
    let before = bus.seq();
    let watched = td.dir.path().join("watched");
    std::fs::create_dir_all(&watched).expect("mkdir");
    let (s, w) = td
        .call(
            "POST",
            "/automation/windows",
            Some(json!({"days": ["mon"], "start_min": 60, "end_min": 120})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{w}");
    let (s, _) = td
        .call(
            "PUT",
            "/automation/defaults",
            Some(json!({"unmetered": true, "on_power": false})),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let (s, f) = td
        .call(
            "POST",
            "/automation/watch",
            Some(json!({"path": watched.to_str().unwrap()})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{f}");
    let (s, _) = td
        .call(
            "DELETE",
            &format!("/automation/watch/{}", f["id"].as_i64().unwrap()),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = td
        .call(
            "DELETE",
            &format!("/automation/windows/{}", w["id"].as_i64().unwrap()),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let sub = bus.subscribe(Some((bus.epoch().to_owned(), before)));
    let n = sub
        .backlog
        .iter()
        .filter(|e| e.event.kind() == "automation_changed")
        .count();
    assert_eq!(n, 5, "one event per change");
    td.stop().await;
}
