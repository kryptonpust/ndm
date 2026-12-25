//! `ndm native-host run` as a browser would use it: the real binary over
//! pipes, with a real auto-started daemon and the fixture HTTP server.
#![allow(missing_docs)]
#![cfg(unix)]

#[path = "../../ndm-engine/tests/common/mod.rs"]
mod common;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::header;
use axum::routing::any;
use common::{Behavior, Fixture, pattern};
use ndm_client::{Client, ClientConfig, Paths};
use serde_json::{Value, json};

struct Host {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: mpsc::Receiver<Value>,
}

impl Host {
    fn start(home: &std::path::Path) -> Host {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ndm"));
        for k in [
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
            "NDM_HOME",
        ] {
            c.env_remove(k);
        }
        let mut child = c
            .arg("--home")
            .arg(home)
            .arg("--no-cache")
            .args(["native-host", "run", "--app", "/usr/bin/true"])
            // what Chrome appends
            .arg(format!(
                "chrome-extension://{}/",
                "kkmpcpgonjhbkbhmjaeeebllklbjbned"
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn host");
        let mut out = child.stdout.take().expect("stdout");
        let stdin = child.stdin.take();
        let (tx, frames) = mpsc::channel();
        std::thread::spawn(move || {
            loop {
                let mut len = [0u8; 4];
                if out.read_exact(&mut len).is_err() {
                    return;
                }
                let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
                if out.read_exact(&mut body).is_err() {
                    return;
                }
                let v: Value = serde_json::from_slice(&body).expect("the host speaks JSON only");
                if tx.send(v).is_err() {
                    return;
                }
            }
        });
        Host {
            child,
            stdin,
            frames,
        }
    }

    fn send(&mut self, v: &Value) {
        let body = serde_json::to_vec(v).expect("json");
        let w = self.stdin.as_mut().expect("stdin open");
        w.write_all(&(body.len() as u32).to_le_bytes())
            .expect("write");
        w.write_all(&body).expect("write");
        w.flush().expect("flush");
    }

    /// Next frame, whatever it is.
    fn next(&self, secs: u64) -> Value {
        self.frames
            .recv_timeout(Duration::from_secs(secs))
            .expect("a frame from the host")
    }

    /// The reply with this id (events that arrive first are returned to `seen`).
    fn call(&mut self, v: &Value, seen: &mut Vec<Value>) -> Value {
        self.send(v);
        let id = &v["id"];
        loop {
            let f = self.next(30);
            if &f["id"] == id {
                return f;
            }
            seen.push(f);
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn stop_daemon(home: &std::path::Path) {
    let _ = Command::new(env!("CARGO_BIN_EXE_ndm"))
        .arg("--home")
        .arg(home)
        .args(["daemon", "stop"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn wait_until(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_extension_adds_follows_and_replaces_downloads() {
    let data = pattern(400_000, 7);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let tmp = tempfile::tempdir().expect("tmp");
    let home = tmp.path().join("h");
    let out_dir = tmp.path().join("out");
    let paths = Paths::in_home(&home);
    let mut host = Host::start(&home);
    let mut seen = Vec::new();

    // Handshake: starts the daemon and gets the host its own token.
    let hello = host.call(&json!({"id": 1, "type": "hello"}), &mut seen);
    assert_eq!(hello["ok"], true, "{hello}");
    assert_eq!(hello["protocol"], 1);
    assert_eq!(hello["daemon"]["ok"], true, "{hello}");

    let boot = Client::connect(ClientConfig::new(&paths))
        .await
        .expect("connect");
    let mut settings = boot.settings().await.expect("settings");
    settings.default_download_dir = Some(out_dir.to_string_lossy().into_owned());
    boot.set_settings(&settings).await.expect("set settings");

    // The host's token has its own scope, lives in a private file, and may not stop the daemon.
    let token_file = home.join("browser-token");
    let token = std::fs::read_to_string(&token_file).expect("token file");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&token_file)
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let scopes: Vec<String> = boot
        .list_tokens()
        .await
        .expect("tokens")
        .iter()
        .map(|t| t.scope.to_string())
        .collect();
    assert!(scopes.contains(&"browser".to_owned()), "{scopes:?}");
    let as_browser = Client::connect(ClientConfig::new(&paths).with_token(token.trim()))
        .await
        .expect("connect as browser");
    assert_eq!(as_browser.list_jobs().await.expect("list").jobs.len(), 0);
    let denied = as_browser
        .shutdown()
        .await
        .expect_err("browser may not stop the daemon");
    assert_eq!(denied.code(), Some(ndm_proto::ErrorCode::Forbidden));

    // Follow changes.
    let sub = host.call(&json!({"id": 2, "type": "subscribe"}), &mut seen);
    assert_eq!(sub["ok"], true);

    // Add with cookies: only the one for the download's own host reaches the server.
    let add = host.call(
        &json!({
            "id": 3, "type": "add", "url": fx.url("/file"),
            "referrer": "https://example.org/page#x", "page_url": "https://example.org/page",
            "user_agent": "TestBrowser/1",
            "cookies": [
                {"name": "sid", "value": "abc", "domain": "127.0.0.1", "host_only": true, "path": "/"},
                {"name": "other", "value": "no", "domain": ".evil.example", "path": "/"}
            ],
        }),
        &mut seen,
    );
    assert_eq!(add["ok"], true, "{add}");
    assert_eq!(add["created"], true);
    assert_eq!(
        (add["cookies_sent"].clone(), add["cookies_dropped"].clone()),
        (json!(1), json!(1))
    );
    let job_id = add["job"]["id"].as_str().expect("id").to_owned();

    // Events arrive (throttled into "jobs" frames) until the row says done.
    let end = Instant::now() + Duration::from_secs(30);
    let mut done = false;
    let mut event_frames = 0;
    while !done {
        assert!(Instant::now() < end, "no done event; saw {seen:?}");
        let f = host.next(30);
        if f["type"] == "event" && f["event"] == "jobs" {
            event_frames += 1;
            done = f["jobs"]
                .as_array()
                .expect("rows")
                .iter()
                .any(|r| r["id"] == job_id.as_str() && r["state"] == "done");
        }
    }
    assert!(event_frames >= 1);
    assert_eq!(std::fs::read(out_dir.join("file")).expect("file"), data);
    let gets = fx.get_requests();
    assert!(!gets.is_empty());
    for g in &gets {
        assert_eq!(g.cookie.as_deref(), Some("sid=abc"), "{g:?}");
    }

    // List.
    let list = host.call(&json!({"id": 4, "type": "list", "limit": 5}), &mut seen);
    assert_eq!(list["jobs"][0]["id"], job_id.as_str());
    assert_eq!(list["jobs"][0]["state"], "done");
    assert_eq!(list["jobs"][0]["bar"].as_array().expect("bar").len(), 32);
    assert_eq!(list["jobs"][0]["host"], format!("{}", fx.addr));

    // Expired link: the job fails "needs input"; a new add replaces it.
    fx.set(|b| b.always_status = Some(403));
    let bad = host.call(
        &json!({"id": 5, "type": "add", "url": fx.url("/file?sig=old"), "force": true}),
        &mut seen,
    );
    let bad_id = bad["job"]["id"].as_str().expect("id").to_owned();
    wait_until("the failure", 30, || {
        let l = host.call(&json!({"id": 6, "type": "list"}), &mut seen);
        l["jobs"].as_array().expect("jobs").iter().any(|j| {
            j["id"] == bad_id.as_str() && j["state"] == "failed" && j["fail_class"] == "needs_input"
        })
    });
    fx.set(|b| b.always_status = None);
    let fresh = host.call(
        &json!({"id": 7, "type": "add", "url": fx.url("/file?sig=new"), "replaces": bad_id}),
        &mut seen,
    );
    assert_eq!(fresh["ok"], true, "{fresh}");
    assert_eq!(fresh["replaced"], true, "{fresh}");
    let l = host.call(&json!({"id": 8, "type": "list"}), &mut seen);
    assert!(
        l["jobs"]
            .as_array()
            .expect("jobs")
            .iter()
            .all(|j| j["id"] != bad_id.as_str())
    );
    // A finished download is never replaced by this route.
    let keep = host.call(
        &json!({"id": 9, "type": "add", "url": fx.url("/file?sig=n2"), "replaces": job_id}),
        &mut seen,
    );
    assert_eq!(keep["replaced"], false);

    // Other things the popup asks for.
    let bad_url = host.call(
        &json!({"id": 10, "type": "add", "url": "ftp://x/y"}),
        &mut seen,
    );
    assert_eq!(bad_url["error"]["code"], "unsupported_scheme");
    let app = host.call(&json!({"id": 11, "type": "open_app"}), &mut seen);
    assert_eq!(app["ok"], true, "{app}");
    let act = host.call(
        &json!({"id": 12, "type": "job_action", "job_id": job_id, "action": "pause"}),
        &mut seen,
    );
    assert_eq!(
        act["error"]["code"], "conflict",
        "a finished download cannot be paused"
    );

    // Oversized message: answered, then the host ends with a failure status.
    {
        let w = host.stdin.as_mut().expect("stdin");
        w.write_all(&(2u32 * 1024 * 1024).to_le_bytes())
            .expect("write");
        w.flush().expect("flush");
    }
    loop {
        let f = host.next(10);
        if f["error"]["code"] == "message_too_large" {
            break;
        }
    }
    let status = {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(s) = host.child.try_wait().expect("wait") {
                break s;
            }
            assert!(Instant::now() < end, "the host did not stop");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    assert!(!status.success());
    drop(host);
    stop_daemon(&home);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_pipe_ends_the_host_cleanly_and_a_new_host_reuses_its_token() {
    let tmp = tempfile::tempdir().expect("tmp");
    let home: PathBuf = tmp.path().join("h");
    let mut seen = Vec::new();
    let mut first = Host::start(&home);
    let hello = first.call(&json!({"id": 1, "type": "hello"}), &mut seen);
    assert_eq!(hello["daemon"]["ok"], true, "{hello}");
    let token = std::fs::read_to_string(home.join("browser-token")).expect("token");
    first.stdin = None; // the browser goes away
    assert!(first.child.wait().expect("wait").success());

    let mut second = Host::start(&home);
    let hello = second.call(&json!({"id": 1, "type": "hello"}), &mut seen);
    assert_eq!(hello["daemon"]["ok"], true);
    assert_eq!(
        std::fs::read_to_string(home.join("browser-token")).expect("token"),
        token,
        "the saved token is reused, not minted again"
    );
    drop(second);
    stop_daemon(&home);
}

/// Run from an AppImage, the launcher names the `.AppImage` file, not the
/// temporary mount; once that file is gone the status says so.
#[cfg(target_os = "linux")]
#[test]
fn an_appimage_registers_its_file() {
    let tmp = tempfile::tempdir().expect("tmp");
    let image = tmp.path().join("my apps/NDM.AppImage");
    std::fs::create_dir_all(image.parent().expect("parent")).expect("mkdir");
    std::fs::write(&image, b"x").expect("write");
    let user = tmp.path().join("user");
    let home = tmp.path().join("h");
    let appdir = std::path::Path::new(env!("CARGO_BIN_EXE_ndm"))
        .parent()
        .expect("dir");
    let ndm = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_ndm"))
            .env_remove("NDM_HOME")
            .env("HOME", &user)
            .env("APPIMAGE", &image)
            .env("APPDIR", appdir)
            .arg("--home")
            .arg(&home)
            .arg("native-host")
            .args(args)
            .output()
            .expect("run ndm");
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).expect("utf8")
    };
    let chromium = |status: String| -> Value {
        status
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).expect("json"))
            .find(|v| v["browser"] == "chromium")
            .expect("chromium")["installed"]
            .clone()
    };
    ndm(&["install", "--browser", "chromium"]);
    let launcher = home.join("native-host/ndm-native-host");
    let script = std::fs::read_to_string(&launcher).expect("launcher");
    assert_eq!(
        script,
        format!(
            "#!/bin/sh\nexec '{}' --cli --home '{}' native-host run \"$@\"\n",
            image.display(),
            home.display()
        )
    );
    assert_eq!(chromium(ndm(&["status"])), true);
    std::fs::remove_file(&image).expect("remove");
    assert_eq!(chromium(ndm(&["status"])), false);
}

// ---------------------------------------------------------------------------
// What the browser is receiving against what NDM is given
// ---------------------------------------------------------------------------

const SIGN_IN: &str = "<!doctype html><title>Sign in</title><p>Please sign in.";

/// `/locked` answers with a sign-in page of known length, `/chunked` with one of none;
/// also the videos.
fn login_walls() -> Router {
    // A video of one piece (packets of a transport stream), and a broadcast that goes on.
    let media = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\np.ts\n";
    let whole = format!("{media}#EXT-X-ENDLIST\n");
    let mut piece = vec![0u8; 188 * 4];
    piece.iter_mut().step_by(188).for_each(|b| *b = 0x47);
    Router::new()
        .route("/film.m3u8", any(move || async move { whole }))
        .route("/live.m3u8", any(move || async move { media }))
        .route("/p.ts", any(move || async move { piece }))
        .route(
            "/locked",
            any(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    SIGN_IN,
                )
            }),
        )
        .route(
            "/chunked",
            any(|| async {
                let part = Ok::<_, std::io::Error>(SIGN_IN.as_bytes());
                (
                    [(header::CONTENT_TYPE, "text/html")],
                    Body::from_stream(futures::stream::iter([part])),
                )
            }),
        )
}

/// A host with a daemon that saves into `out`.
struct Site {
    fx: std::sync::Arc<Fixture>,
    host: Host,
    client: Client,
    home: PathBuf,
    out: PathBuf,
    _tmp: tempfile::TempDir,
    id: u64,
}

impl Site {
    async fn start() -> Site {
        let fx = Fixture::start_with_routes(
            vec![pattern(400_000, 7)],
            Behavior::default(),
            login_walls(),
        )
        .await;
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("h");
        let out = tmp.path().join("out");
        std::fs::create_dir(&out).expect("out");
        let mut host = Host::start(&home);
        host.call(&json!({"id": 0, "type": "hello"}), &mut Vec::new());
        let client = Client::connect(ClientConfig::new(&Paths::in_home(&home)))
            .await
            .expect("connect");
        let mut settings = client.settings().await.expect("settings");
        settings.default_download_dir = Some(out.to_string_lossy().into_owned());
        client.set_settings(&settings).await.expect("set settings");
        Site {
            fx,
            host,
            client,
            home,
            out,
            _tmp: tmp,
            id: 0,
        }
    }

    /// An "add" of `path` with what the browser would say about its own copy.
    #[allow(clippy::needless_pass_by_value)]
    fn add(&mut self, path: &str, browser: Value) -> Value {
        self.id += 1;
        let mut msg = json!({"id": self.id, "type": "add", "url": self.fx.url(path)});
        for (k, v) in browser.as_object().expect("object") {
            msg[k] = v.clone();
        }
        self.host.call(&msg, &mut Vec::new())
    }

    async fn jobs(&self) -> usize {
        self.client.list_jobs().await.expect("list").jobs.len()
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.out)
            .expect("out")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        stop_daemon(&self.home);
    }
}

fn file_of(size: u64) -> Value {
    json!({"size": size, "mime": "application/octet-stream"})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_size_is_accepted() {
    let mut s = Site::start().await;
    let add = s.add("/file", file_of(400_000));
    assert_eq!(add["ok"], true, "{add}");
    assert_eq!(s.jobs().await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_page_is_refused_and_nothing_is_left_behind() {
    let mut s = Site::start().await;
    // A file that was there before, with the name the download would have had.
    std::fs::write(s.out.join("locked"), b"mine").expect("write");
    for (path, browser) in [
        ("/locked", file_of(400_000)),
        ("/chunked", file_of(400_000)),
        // The browser does not know the size either.
        ("/chunked", json!({"mime": "application/zip"})),
    ] {
        let add = s.add(path, browser);
        assert_eq!(add["error"]["code"], "not_the_same_file", "{path}: {add}");
        assert_eq!(s.jobs().await, 0, "{path}");
        assert_eq!(s.files(), ["locked"], "{path}");
    }
    assert_eq!(std::fs::read(s.out.join("locked")).expect("read"), b"mine");
    // A download that is a web page to the browser, too, is what was asked for.
    let add = s.add("/chunked", json!({"mime": "text/html"}));
    assert_eq!(add["ok"], true, "{add}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_403_is_refused() {
    let mut s = Site::start().await;
    s.fx.set(|b| b.always_status = Some(403));
    let add = s.add("/file", file_of(400_000));
    assert_eq!(add["error"]["code"], "needs_login", "{add}");
    assert_eq!(s.jobs().await, 0);
    assert!(s.files().is_empty(), "{:?}", s.files());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_has_not_answered_in_time_is_taken_at_its_word() {
    let mut s = Site::start().await;
    s.fx.set(|b| b.stall_headers = 100);
    let start = Instant::now();
    let add = s.add("/file", file_of(400_000));
    assert_eq!(add["ok"], true, "{add}");
    assert!(start.elapsed() >= Duration::from_secs(9), "it waited");
    assert!(
        start.elapsed() < Duration::from_secs(20),
        "but not for ever"
    );
    assert_eq!(s.jobs().await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_download_that_was_there_before_is_never_removed() {
    let mut s = Site::start().await;
    // "Download with NDM" on a link: nothing to compare with, so the page is saved.
    let first = s.add("/locked", json!({}));
    assert_eq!(first["ok"], true, "{first}");
    wait_until("the page to be saved", 30, || s.files() == ["locked"]);
    let again = s.add("/locked", file_of(400_000));
    assert_eq!(again["error"]["code"], "not_the_same_file", "{again}");
    assert_eq!(s.jobs().await, 1);
    assert_eq!(s.files(), ["locked"]);

    // A failed download stays when the new link turns out to be no better.
    s.fx.set(|b| b.always_status = Some(403));
    let old = s.add("/file?sig=old", json!({}));
    let old_id = old["job"]["id"].as_str().expect("id").to_owned();
    let end = Instant::now() + Duration::from_secs(30);
    while s.jobs().await < 2 || !failed(&s, &old_id).await {
        assert!(Instant::now() < end, "the old link did not fail");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut browser = file_of(400_000);
    browser["replaces"] = json!(old_id);
    browser["force"] = json!(true);
    let new = s.add("/file?sig=new", browser);
    assert_eq!(new["error"]["code"], "needs_login", "{new}");
    assert!(failed(&s, &old_id).await);
    assert_eq!(s.jobs().await, 2);
}

async fn failed(s: &Site, id: &str) -> bool {
    s.client
        .get_job(id.parse().expect("id"))
        .await
        .is_ok_and(|j| matches!(j.state, ndm_types::JobState::Failed(_)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_video_in_pieces_is_saved_as_the_video_or_refused_in_words() {
    let mut s = Site::start().await;
    // As the browser caught the little list itself: it is not what NDM saves.
    let add = s.add(
        "/film.m3u8",
        json!({"size": 80, "mime": "application/vnd.apple.mpegurl", "name": "My film"}),
    );
    assert_eq!(add["ok"], true, "{add}");
    let saved = s.out.join("My film.ts");
    wait_until("the video", 20, || saved.exists());

    let live = s.add("/live.m3u8", json!({}));
    assert_eq!(live["error"]["code"], "video_refused", "{live}");
    let why = live["error"]["message"].as_str().expect("words");
    assert!(why.contains("live broadcast"), "{why}");
    let closed = s.add("/film.m3u8", json!({"referrer": "https://youtube.com/w"}));
    assert_eq!(closed["ok"], false, "{closed}");
    assert_eq!(s.jobs().await, 1);
}
