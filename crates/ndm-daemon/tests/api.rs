//! API integration tests: a real daemon (engine, store, queue, router) in
//! this process on a socket in a temp directory, driven with raw HTTP so
//! status codes and headers are visible. The client library has its own tests.
#![allow(missing_docs)]

#[path = "../../ndm-engine/tests/common/mod.rs"]
mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use bytes::Bytes;
use common::{Behavior, Fixture, pattern, sha256_hex, test_config};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use ndm_api::JobService;
use ndm_daemon::{Daemon, DaemonConfig, RunningDaemon};
use ndm_proto::{JobView, Paths};
use ndm_store::Store;
use ndm_types::{JobId, JobRequest, JobState, Source};
use serde_json::{Value, json};

struct Td {
    dir: tempfile::TempDir,
    paths: Paths,
    daemon: Option<RunningDaemon>,
    token: String,
}

impl Td {
    async fn start() -> Self {
        Self::start_in(tempfile::tempdir().expect("tmp")).await
    }

    async fn start_in(dir: tempfile::TempDir) -> Self {
        Self::start_cfg(dir, test_config()).await
    }

    async fn start_cfg(dir: tempfile::TempDir, engine: ndm_engine::EngineConfig) -> Self {
        let paths = Paths::in_home(dir.path());
        let daemon = Daemon::start(DaemonConfig {
            paths: paths.clone(),
            engine,
            torrent: ndm_daemon::TorrentNet::Local,
            mesh: ndm_daemon::MeshNet::Loopback,
        })
        .await
        .expect("start daemon");
        let token = ndm_proto::paths::read_token_file(&paths.token_file).expect("token file");
        Self {
            dir,
            paths,
            daemon: Some(daemon),
            token,
        }
    }

    /// Graceful shutdown; returns the directory so the daemon can be restarted in it.
    async fn stop(mut self) -> tempfile::TempDir {
        self.daemon.take().expect("running").shutdown().await;
        self.dir
    }

    fn out(&self) -> PathBuf {
        self.dir.path().join("out")
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call_as(Some(&self.token), method, path, body).await
    }

    async fn call_as(
        &self,
        token: Option<&str>,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let resp = send(&self.paths, method, path, token, body, None).await;
        let status = resp.status();
        let bytes = resp.into_body().collect().await.expect("body").to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).expect("json body")
        };
        (status, value)
    }

    fn request(&self, url: &str, connections: u32) -> JobRequest {
        common::request(url, &self.out(), connections)
    }

    async fn submit_raw(&self, req: &JobRequest, force: bool) -> (StatusCode, Value) {
        self.call(
            "POST",
            "/jobs",
            Some(json!({"request": serde_json::to_value(req).expect("req"), "force": force})),
        )
        .await
    }

    /// Submit and return the job id.
    async fn submit(&self, url: &str, connections: u32) -> String {
        let (status, body) = self
            .submit_raw(&self.request(url, connections), false)
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["job"]["id"].as_str().expect("id").to_owned()
    }

    async fn job(&self, id: &str) -> Value {
        let (status, body) = self.call("GET", &format!("/jobs/{id}"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn wait_job(&self, id: &str, what: &str, mut ok: impl FnMut(&Value) -> bool) -> Value {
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
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    async fn wait_state(&self, id: &str, state: &str) -> Value {
        self.wait_job(id, state, |j| j["state"]["state"] == state)
            .await
    }
}

async fn send(
    paths: &Paths,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
    last_event_id: Option<&str>,
) -> hyper::Response<Incoming> {
    let io = ndm_proto::transport::connect(&paths.endpoint)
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
        .header("host", "x");
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    if let Some(id) = last_event_id {
        b = b.header("last-event-id", id);
    }
    let payload = body.map(|v| Bytes::from(v.to_string()));
    if payload.is_some() {
        b = b.header("content-type", "application/json");
    }
    sender
        .send_request(
            b.body(Full::new(payload.unwrap_or_default()))
                .expect("request"),
        )
        .await
        .expect("response")
}

/// A raw SSE connection.
struct Sse {
    body: Incoming,
    buf: String,
}

#[derive(Debug)]
struct Block {
    id: Option<String>,
    event: String,
    data: Value,
}

impl Sse {
    async fn open(td: &Td, last_event_id: Option<&str>) -> Self {
        let resp = send(
            &td.paths,
            "GET",
            "/events",
            Some(&td.token),
            None,
            last_event_id,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get("content-type").expect("content type"),
            "text/event-stream"
        );
        Self {
            body: resp.into_body(),
            buf: String::new(),
        }
    }

    async fn next(&mut self) -> Block {
        loop {
            if let Some(end) = self.buf.find("\n\n") {
                let raw: String = self.buf.drain(..end + 2).collect();
                let mut block = Block {
                    id: None,
                    event: String::new(),
                    data: Value::Null,
                };
                let mut data = String::new();
                for line in raw.lines() {
                    if let Some(v) = line.strip_prefix("id: ") {
                        block.id = Some(v.to_owned());
                    } else if let Some(v) = line.strip_prefix("event: ") {
                        block.event = v.to_owned();
                    } else if let Some(v) = line.strip_prefix("data: ") {
                        data.push_str(v);
                    }
                }
                if block.event.is_empty() {
                    continue; // keep-alive comment
                }
                block.data = serde_json::from_str(&data).expect("event json");
                return block;
            }
            let frame = tokio::time::timeout(Duration::from_secs(10), self.body.frame())
                .await
                .expect("timed out waiting for an event")
                .expect("stream ended")
                .expect("frame");
            if let Ok(d) = frame.into_data() {
                self.buf.push_str(&String::from_utf8_lossy(&d));
            }
        }
    }
}

fn slow(delay_ms: u64) -> Behavior {
    Behavior {
        chunk_delay: Duration::from_millis(delay_ms),
        ..Behavior::default()
    }
}

// ------------------------------------------------------------------ auth

#[tokio::test]
async fn missing_or_wrong_token_is_401_and_public_endpoints_stay_open() {
    let td = Td::start().await;
    for path in [
        "/jobs",
        "/settings",
        "/tokens",
        "/jobs/00000000-0000-0000-0000-000000000000",
    ] {
        for token in [None, Some("ndm_wrong"), Some("")] {
            let (status, body) = td.call_as(token, "GET", path, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} {token:?}");
            assert_eq!(body["error"]["code"], "unauthorized");
        }
    }
    // POST and the event stream are protected too.
    let (status, _) = td.call_as(None, "POST", "/jobs", Some(json!({}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = td.call_as(None, "POST", "/shutdown", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let resp = send(&td.paths, "GET", "/events", None, None, None).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    // A non-bearer scheme is not accepted either.
    let resp = {
        let io = ndm_proto::transport::connect(&td.paths.endpoint)
            .await
            .expect("c");
        let (mut s, c) = hyper::client::conn::http1::handshake(TokioIo::new(io))
            .await
            .expect("h");
        tokio::spawn(async move {
            let _ = c.await;
        });
        s.send_request(
            Request::builder()
                .uri("/jobs")
                .header("host", "x")
                .header("authorization", format!("Basic {}", td.token))
                .body(Full::new(Bytes::new()))
                .expect("req"),
        )
        .await
        .expect("resp")
    };
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // The handshake and the spec need no token; the bootstrap token opens everything.
    let (status, v) = td.call_as(None, "GET", "/version", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["api_version"], ndm_proto::API_VERSION);
    let (status, _) = td.call_as(None, "GET", "/openapi.json", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, list) = td.call("GET", "/jobs", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["jobs"], json!([]));
    td.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn socket_directory_and_token_file_are_private() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let td = Td::start().await;
    let mode =
        |p: &std::path::Path| std::fs::metadata(p).expect("metadata").permissions().mode() & 0o777;
    let sock = &td.paths.endpoint;
    assert!(
        std::fs::metadata(sock)
            .expect("socket")
            .file_type()
            .is_socket()
    );
    assert_eq!(mode(sock), 0o600, "socket");
    assert_eq!(mode(sock.parent().expect("dir")), 0o700, "socket directory");
    assert_eq!(mode(&td.paths.token_file), 0o600, "token file");
    assert_eq!(mode(&td.paths.db), 0o600, "database");
    // The token is stored hashed: the plaintext is nowhere in the database.
    let db = std::fs::read(&td.paths.db).expect("db");
    let wal = std::fs::read(td.paths.db.with_extension("db-wal")).unwrap_or_default();
    for blob in [db, wal] {
        assert!(
            !blob
                .windows(td.token.len())
                .any(|w| w == td.token.as_bytes())
        );
    }
    td.stop().await;
}

#[tokio::test]
async fn tokens_have_scopes_and_can_be_revoked() {
    let td = Td::start().await;
    let (status, made) = td
        .call(
            "POST",
            "/tokens",
            Some(json!({"name": "ci", "scope": "cli"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let cli = made["token"].as_str().expect("token").to_owned();
    assert_eq!(made["info"]["scope"], "cli");
    // A cli token works for jobs, but cannot manage tokens.
    assert_eq!(
        td.call_as(Some(&cli), "GET", "/jobs", None).await.0,
        StatusCode::OK
    );
    let (status, body) = td.call_as(Some(&cli), "GET", "/tokens", None).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::FORBIDDEN, &json!("forbidden"))
    );
    let (status, _) = td
        .call_as(
            Some(&cli),
            "POST",
            "/tokens",
            Some(json!({"name": "x", "scope": "ui"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // An agent token is stored with its scope (what it may do: the agent tests below).
    let (_, agent) = td
        .call(
            "POST",
            "/tokens",
            Some(json!({"name": "claude", "scope": "agent"})),
        )
        .await;
    let (_, list) = td.call("GET", "/tokens", None).await;
    let scopes: Vec<_> = list
        .as_array()
        .expect("array")
        .iter()
        .map(|t| t["scope"].as_str().expect("s"))
        .collect();
    assert_eq!(scopes, ["ui", "cli", "agent"]);
    assert!(!list.to_string().contains(&cli), "tokens are never listed");
    // Revocation takes effect immediately.
    let id = made["info"]["id"].as_str().expect("id");
    let (status, _) = td.call("DELETE", &format!("/tokens/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        td.call_as(Some(&cli), "GET", "/jobs", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        td.call("DELETE", &format!("/tokens/{id}"), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        td.call_as(agent["token"].as_str(), "GET", "/jobs", None)
            .await
            .0,
        StatusCode::OK
    );
    td.stop().await;
}

#[tokio::test]
async fn openapi_describes_the_api() {
    let td = Td::start().await;
    let (_, doc) = td.call_as(None, "GET", "/openapi.json", None).await;
    let paths = doc["paths"].as_object().expect("paths");
    for p in [
        "/version",
        "/jobs",
        "/jobs/{id}",
        "/jobs/{id}/pause",
        "/jobs/{id}/resume",
        "/jobs/{id}/verify",
        "/jobs/{id}/cancel",
        "/jobs/{id}/files",
        "/jobs/{id}/limits",
        "/torrents/inspect",
        "/videos/inspect",
        "/settings",
        "/events",
        "/tokens",
        "/tokens/{id}",
        "/shutdown",
    ] {
        assert!(paths.contains_key(p), "missing {p}");
    }
    assert!(paths["/jobs"]["post"].is_object() && paths["/jobs/{id}"]["delete"].is_object());
    assert_eq!(
        doc["components"]["securitySchemes"]["bearer"]["scheme"],
        "bearer"
    );
    for schema in [
        "JobView",
        "SubmitRequest",
        "Event",
        "JobRequest",
        "JobState",
        "Settings",
        "TorrentInfo",
        "TorrentLive",
        "SelectFiles",
        "SetLimits",
        "InspectRequest",
        "PublisherCheck",
        "CheckSource",
        "ChecksSettings",
    ] {
        assert!(
            doc["components"]["schemas"][schema].is_object(),
            "schema {schema}"
        );
    }
    td.stop().await;
}

#[tokio::test]
async fn a_second_daemon_on_the_same_database_is_refused() {
    let td = Td::start().await;
    let err = Daemon::start(DaemonConfig {
        paths: td.paths.clone(),
        engine: test_config(),
        torrent: ndm_daemon::TorrentNet::Local,
        mesh: ndm_daemon::MeshNet::Loopback,
    })
    .await
    .err()
    .expect("must fail");
    assert!(err.to_string().contains("already using"), "{err:#}");
    // The first daemon still owns the socket.
    assert_eq!(td.call("GET", "/jobs", None).await.0, StatusCode::OK);
    td.stop().await;
}

// ------------------------------------------------------------------ jobs

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submit_is_idempotent_and_downloads_the_file() {
    let data = pattern(600_000, 71);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let td = Td::start().await;
    let req = td.request(&fx.url("/file"), 2);

    let (status, first) = td.submit_raw(&req, false).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(first["created"], true);
    let id = first["job"]["id"].as_str().expect("id").to_owned();
    // The same request while the job is active returns the same job.
    let (status, again) = td.submit_raw(&req, false).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        (&again["job"]["id"], &again["created"]),
        (&json!(id), &json!(false))
    );
    let done = td.wait_state(&id, "done").await;
    assert_eq!(done["receipt"]["sha256"], sha256_hex(&data));
    assert_eq!(done["progress"]["bytes_done"], data.len());
    assert_eq!(std::fs::read(td.out().join("file")).expect("file"), data);

    // After it finished: still the same job, no new request body is fetched.
    let gets = fx.get_requests().len();
    let (status, replay) = td.submit_raw(&req, false).await;
    assert_eq!(
        (status, &replay["job"]["id"], &replay["created"]),
        (StatusCode::OK, &json!(id), &json!(false))
    );
    assert_eq!(
        fx.get_requests().len(),
        gets,
        "an idempotent replay must not download"
    );
    // A different idempotency key, or `force`, makes a new job.
    let mut keyed = req.clone();
    keyed.client_key = Some("other".into());
    let (status, keyed) = td.submit_raw(&keyed, false).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_ne!(keyed["job"]["id"], json!(id));
    let (status, forced) = td.submit_raw(&req, true).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_ne!(forced["job"]["id"], json!(id));
    // Relative destinations are refused.
    let mut rel = req.clone();
    rel.dest = ndm_types::Destination::Dir {
        path: "relative".into(),
    };
    assert_eq!(td.submit_raw(&rel, false).await.0, StatusCode::BAD_REQUEST);
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_identical_submits_create_one_job() {
    let fx = Fixture::start(vec![pattern(300_000, 72)], slow(5)).await;
    let td = std::sync::Arc::new(Td::start().await);
    let req = td.request(&fx.url("/file"), 1);
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let (td, req) = (td.clone(), req.clone());
        tasks.push(tokio::spawn(
            async move { td.submit_raw(&req, false).await },
        ));
    }
    let mut created = 0;
    let mut ids = std::collections::HashSet::new();
    for t in tasks {
        let (status, body) = t.await.expect("join");
        created += usize::from(status == StatusCode::CREATED);
        ids.insert(body["job"]["id"].as_str().expect("id").to_owned());
    }
    assert_eq!((created, ids.len()), (1, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_resume_cancel_delete() {
    let data = pattern(2 << 20, 73);
    let fx = Fixture::start(vec![data.clone()], slow(10)).await;
    let td = Td::start().await;

    // pause -> progress is kept and frozen -> resume completes the same file
    let id = td.submit(&fx.url("/file"), 2).await;
    td.wait_job(&id, "progress", |j| {
        j["progress"]["bytes_done"].as_u64().unwrap_or(0) > 100_000
    })
    .await;
    let (status, paused) = td.call("POST", &format!("/jobs/{id}/pause"), None).await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["state"]["state"], "paused");
    let frozen = paused["progress"]["bytes_done"].as_u64().expect("bytes");
    assert!(frozen > 0 && frozen < data.len() as u64);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(td.job(&id).await["progress"]["bytes_done"], frozen);
    assert_eq!(
        td.call("POST", &format!("/jobs/{id}/pause"), None).await.0,
        StatusCode::OK
    );
    let (status, _) = td.call("POST", &format!("/jobs/{id}/resume"), None).await;
    assert_eq!(status, StatusCode::OK);
    let done = td.wait_state(&id, "done").await;
    assert_eq!(done["receipt"]["sha256"], sha256_hex(&data));
    assert!(
        done["receipt"]["bytes_downloaded"].as_u64().expect("n") < data.len() as u64,
        "resumed, not restarted"
    );
    // finished jobs cannot be paused, cancelled or resumed
    for action in ["pause", "cancel", "resume"] {
        assert_eq!(
            td.call("POST", &format!("/jobs/{id}/{action}"), None)
                .await
                .0,
            StatusCode::CONFLICT,
            "{action}"
        );
    }

    // cancel a running job; a cancelled job can be resumed (queued again)
    let id2 = td.submit(&fx.url("/file?b"), 2).await;
    td.wait_job(&id2, "progress", |j| {
        j["progress"]["bytes_done"].as_u64().unwrap_or(0) > 0
    })
    .await;
    let (status, cancelled) = td.call("POST", &format!("/jobs/{id2}/cancel"), None).await;
    assert_eq!(
        (status, &cancelled["state"]["state"]),
        (StatusCode::OK, &json!("cancelled"))
    );
    assert_eq!(
        td.call("POST", &format!("/jobs/{id2}/cancel"), None)
            .await
            .0,
        StatusCode::OK
    );

    // delete a running job: gone at once, part file removed
    let id3 = td.submit(&fx.url("/file?c"), 2).await;
    td.wait_job(&id3, "transfer", |j| j["resolved"].is_object())
        .await;
    assert_eq!(
        td.call("DELETE", &format!("/jobs/{id3}"), None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        td.call("GET", &format!("/jobs/{id3}"), None).await.0,
        StatusCode::NOT_FOUND
    );
    // deleting a cancelled job, and a finished one (its file stays)
    assert_eq!(
        td.call("DELETE", &format!("/jobs/{id2}"), None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        td.call("DELETE", &format!("/jobs/{id}"), None).await.0,
        StatusCode::OK
    );
    assert_eq!(
        td.call("DELETE", &format!("/jobs/{id}"), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        std::fs::read(td.out().join("file")).expect("file kept"),
        data
    );
    let leftovers: Vec<_> = std::fs::read_dir(td.out())
        .expect("out")
        .map(|e| e.expect("e").file_name())
        .collect();
    assert_eq!(
        leftovers.len(),
        1,
        "only the finished file remains: {leftovers:?}"
    );
    let (_, list) = td.call("GET", "/jobs", None).await;
    assert_eq!(list["jobs"], json!([]));
    // bad ids
    assert_eq!(
        td.call("GET", "/jobs/not-an-id", None).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        td.call(
            "POST",
            "/jobs/00000000-0000-4000-8000-000000000000/pause",
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn views_never_contain_cookies_or_secret_headers() {
    let fx = Fixture::start(vec![pattern(400_000, 74)], slow(5)).await;
    let td = Td::start().await;
    let mut req = td.request(&fx.url("/file"), 1);
    req.cookies.push("sid=hunter2");
    req.headers
        .push(("Authorization".into(), "Bearer topsecret".into()));
    req.headers
        .push(("Referer".into(), "http://example.com/".into()));
    let (status, body) = td.submit_raw(&req, false).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = body["job"]["id"].as_str().expect("id").to_owned();
    let mut sse = Sse::open(&td, None).await;
    let (_, list) = td.call("GET", "/jobs", None).await;
    let mut all = vec![
        body.to_string(),
        list.to_string(),
        td.job(&id).await.to_string(),
    ];
    td.wait_state(&id, "done").await;
    all.push(td.job(&id).await.to_string());
    all.push(sse.next().await.data.to_string());
    for text in all {
        assert!(
            !text.contains("hunter2") && !text.contains("topsecret"),
            "{text}"
        );
    }
    td.stop().await;
}

#[tokio::test]
async fn settings_round_trip_validate_and_announce() {
    let td = Td::start().await;
    let (status, s) = td.call("GET", "/settings", None).await;
    assert_eq!(
        (status, &s["max_concurrent_jobs"]),
        (StatusCode::OK, &json!(4))
    );
    let mut sse = Sse::open(&td, None).await;
    assert_eq!(sse.next().await.event, "hello");
    let mut new = s.clone();
    new["max_concurrent_jobs"] = json!(2);
    new["default_download_dir"] = json!("/data/dl");
    let (status, put) = td.call("PUT", "/settings", Some(new.clone())).await;
    assert_eq!((status, &put), (StatusCode::OK, &new));
    assert_eq!(td.call("GET", "/settings", None).await.1, new);
    let ev = sse.next().await;
    assert_eq!(ev.event, "settings_changed");
    assert_eq!(ev.data["event"]["settings"]["max_concurrent_jobs"], 2);
    let mut bad = new.clone();
    bad["max_concurrent_jobs"] = json!(0);
    let (status, err) = td.call("PUT", "/settings", Some(bad)).await;
    assert_eq!(
        (status, &err["error"]["code"]),
        (StatusCode::BAD_REQUEST, &json!("bad_request"))
    );
    // settings survive a restart
    let dir = td.stop().await;
    let td = Td::start_in(dir).await;
    assert_eq!(td.call("GET", "/settings", None).await.1, new);
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn max_concurrent_jobs_is_enforced_by_the_queue() {
    let fx = Fixture::start(vec![pattern(1 << 20, 75)], slow(10)).await;
    let td = Td::start().await;
    let mut s = td.call("GET", "/settings", None).await.1;
    s["max_concurrent_jobs"] = json!(1);
    td.call("PUT", "/settings", Some(s)).await;
    let a = td.submit(&fx.url("/file?a"), 1).await;
    let b = td.submit(&fx.url("/file?b"), 1).await;
    td.wait_job(&a, "a transferring", |j| {
        j["progress"]["bytes_done"].as_u64().unwrap_or(0) > 0
    })
    .await;
    assert_eq!(
        td.job(&b).await["state"]["state"],
        "queued",
        "second job waits for a slot"
    );
    td.wait_state(&a, "done").await;
    td.wait_state(&b, "done").await;
    td.stop().await;
}

// ---------------------------------------------------------------- events

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn event_stream_resumes_after_a_dropped_connection_without_gaps() {
    let fx = Fixture::start(vec![pattern(200_000, 76)], Behavior::default()).await;
    let td = Td::start().await;

    let mut a = Sse::open(&td, None).await;
    let hello = a.next().await;
    assert_eq!(hello.event, "hello");
    let epoch = hello.data["epoch"].as_str().expect("epoch").to_owned();
    td.submit(&fx.url("/file?1"), 1).await;
    let added = loop {
        let b = a.next().await;
        if b.event == "job_added" {
            break b;
        }
    };
    let (id_epoch, seq) = added
        .id
        .as_deref()
        .expect("id")
        .rsplit_once(':')
        .expect("epoch:seq");
    assert_eq!(id_epoch, epoch);
    let last_seq: u64 = seq.parse().expect("seq");
    let last_id = added.id.clone().expect("id");
    drop(a); // connection dropped

    // Things happen while nobody listens.
    let second = td.submit(&fx.url("/file?2"), 1).await;
    td.wait_state(&second, "done").await;

    let mut b = Sse::open(&td, Some(&last_id)).await;
    let hello = b.next().await;
    assert_eq!(hello.event, "hello");
    let head = hello.data["seq"].as_u64().expect("seq");
    assert!(head > last_seq + 1);
    let mut seen = Vec::new();
    while seen.last().copied().unwrap_or(last_seq) < head {
        let ev = b.next().await;
        assert_ne!(ev.event, "resync", "the events are still buffered");
        seen.push(ev.data["seq"].as_u64().expect("seq"));
    }
    let expected: Vec<u64> = (last_seq + 1..=head).collect();
    assert_eq!(
        seen, expected,
        "exactly the missed events, in order, none twice"
    );

    // Unknown epoch (a restarted daemon) or an impossible sequence: resync.
    for bogus in ["deadbeef0000:1".to_owned(), format!("{epoch}:999999")] {
        let mut c = Sse::open(&td, Some(&bogus)).await;
        assert_eq!(c.next().await.event, "hello");
        assert_eq!(c.next().await.event, "resync", "{bogus}");
    }
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn progress_events_are_coalesced_to_four_per_second() {
    let fx = Fixture::start(vec![pattern(2 << 20, 77)], slow(10)).await;
    let td = Td::start().await;
    let mut sse = Sse::open(&td, None).await;
    let id = td.submit(&fx.url("/file"), 1).await;
    let started = Instant::now();
    let (mut progress, mut last_seq) = (0u32, 0u64);
    loop {
        let ev = sse.next().await;
        let seq = ev.data["seq"].as_u64().unwrap_or(0);
        assert!(seq == 0 || seq > last_seq, "sequence numbers increase");
        last_seq = last_seq.max(seq);
        if ev.event == "job_progress" {
            progress += 1;
        }
        if ev.event == "job_changed" && ev.data["event"]["job"]["state"]["state"] == "done" {
            break;
        }
    }
    let secs = started.elapsed().as_secs_f64();
    assert!(secs > 0.8, "the transfer should take a while ({secs:.2}s)");
    assert!(progress >= 2, "progress is reported ({progress})");
    // 4 Hz plus one for rounding at the start and the end.
    assert!(
        f64::from(progress) <= secs * 4.0 + 2.0,
        "{progress} progress events in {secs:.2}s exceeds 4 Hz"
    );
    td.job(&id).await;
    td.stop().await;
}

// ------------------------------------------------------------- shutdown

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_checkpoints_and_requeues_and_a_restart_resumes() {
    let data = pattern(3 << 20, 78);
    let fx = Fixture::start(vec![data.clone()], slow(10)).await;
    let td = Td::start().await;
    let id = td.submit(&fx.url("/file"), 2).await;
    let paused_by_user = td.submit(&fx.url("/file?paused"), 1).await;
    td.call("POST", &format!("/jobs/{paused_by_user}/pause"), None)
        .await;
    td.wait_job(&id, "progress", |j| {
        j["progress"]["bytes_done"].as_u64().unwrap_or(0) > 200_000
    })
    .await;

    let dir = td.stop().await;
    // With the daemon gone the store can be opened: the running job is queued
    // again (not paused), the user's pause is kept.
    {
        let store = Store::open(&dir.path().join("ndm.db")).expect("reopen");
        let jobs = store.list_jobs().expect("jobs");
        let state = |id: &str| {
            jobs.iter()
                .find(|j| j.id.to_string() == id)
                .expect("job")
                .state
                .clone()
        };
        assert_eq!(state(&id), JobState::Queued);
        assert_eq!(state(&paused_by_user), JobState::Paused);
    }
    assert!(
        !dir.path().join("run").join("ndm.sock").exists(),
        "socket removed"
    );

    let td = Td::start_in(dir).await;
    let done = td.wait_state(&id, "done").await;
    assert_eq!(done["receipt"]["sha256"], sha256_hex(&data));
    let fetched = done["receipt"]["bytes_downloaded"].as_u64().expect("n");
    assert!(
        fetched < data.len() as u64,
        "resumed from the checkpoint ({fetched} bytes)"
    );
    assert_eq!(std::fs::read(td.out().join("file")).expect("file"), data);
    assert_eq!(
        td.job(&paused_by_user).await["state"]["state"],
        "paused",
        "still paused"
    );
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_shutdown_asks_the_daemon_to_exit() {
    let td = Td::start().await;
    let daemon = td.daemon.as_ref().expect("running");
    let waiter = tokio::time::timeout(Duration::from_secs(5), daemon.shutdown_requested());
    let (status, _) = td.call("POST", "/shutdown", None).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    waiter.await.expect("shutdown_requested fired");
    td.stop().await;
}

// ------------------------------------------------------- delete modes

/// A "trash" that is a directory, so tests never touch the real one.
struct ScratchTrash {
    dir: PathBuf,
    items: std::sync::Mutex<Vec<(PathBuf, PathBuf)>>,
}

impl ScratchTrash {
    fn new(dir: PathBuf) -> std::sync::Arc<Self> {
        std::fs::create_dir_all(&dir).expect("trash dir");
        std::sync::Arc::new(Self {
            dir,
            items: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn count(&self) -> usize {
        self.items.lock().expect("lock").len()
    }
}

impl ndm_api::FileOps for ScratchTrash {
    fn trash(&self, path: &std::path::Path) -> std::io::Result<()> {
        let mut items = self.items.lock().expect("lock");
        let to = self.dir.join(format!("{}-{}", items.len(), "item"));
        std::fs::rename(path, &to)?;
        items.push((path.to_path_buf(), to));
        Ok(())
    }

    fn restore(&self, path: &std::path::Path) -> std::io::Result<()> {
        let mut items = self.items.lock().expect("lock");
        let at = items
            .iter()
            .rposition(|(from, _)| from == path)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))?;
        let (_, trashed) = items.remove(at);
        std::fs::rename(trashed, path)
    }

    fn can_restore(&self) -> bool {
        true
    }
}

fn cached_config(dir: &std::path::Path, mode: ndm_engine::CacheMode) -> ndm_engine::EngineConfig {
    ndm_engine::EngineConfig {
        cache: Some(ndm_engine::CacheConfig {
            dir: dir.join("cache"),
            mode,
            max_bytes: None,
        }),
        ..test_config()
    }
}

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.map(|e| e.expect("e").file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delete_modes_on_finished_and_running_jobs() {
    let data = pattern(512 << 10, 5);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let td = Td::start().await;
    let trash = ScratchTrash::new(td.dir.path().join("trash"));
    td.daemon
        .as_ref()
        .expect("daemon")
        .service()
        .set_file_ops(trash.clone());

    // default (no mode) = list_only: the file stays
    let a = td.submit(&fx.url("/file?a"), 2).await;
    td.wait_state(&a, "done").await;
    let (status, out) = td.call("DELETE", &format!("/jobs/{a}"), None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        (&out["mode"], &out["file"], &out["undoable"]),
        (&json!("list_only"), &json!("kept"), &json!(false))
    );
    assert_eq!(std::fs::read(td.out().join("file")).expect("kept"), data);

    // trash: the file goes to the trash, the job leaves the list, undo brings both back
    let b = td.submit(&fx.url("/file?b"), 2).await;
    let done = td.wait_state(&b, "done").await;
    let path = done["receipt"]["path"].as_str().expect("path").to_owned();
    let (status, out) = td
        .call("DELETE", &format!("/jobs/{b}?mode=trash"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        (&out["file"], &out["undoable"], &out["path"]),
        (&json!("trashed"), &json!(true), &json!(path))
    );
    assert!(!std::path::Path::new(&path).exists());
    assert_eq!(trash.count(), 1);
    assert_eq!(
        td.call("GET", &format!("/jobs/{b}"), None).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, back) = td.call("POST", &format!("/jobs/{b}/restore"), None).await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(back["state"]["state"], "done");
    assert_eq!(back["receipt"], done["receipt"]);
    assert_eq!(std::fs::read(&path).expect("restored"), data);
    // a second undo has nothing to undo
    assert_eq!(
        td.call("POST", &format!("/jobs/{b}/restore"), None).await.0,
        StatusCode::NOT_FOUND
    );

    // permanent: gone for good, nothing to undo
    let (status, out) = td
        .call("DELETE", &format!("/jobs/{b}?mode=permanent"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        (&out["file"], &out["undoable"]),
        (&json!("deleted"), &json!(false))
    );
    assert!(!std::path::Path::new(&path).exists());
    assert_eq!(
        td.call("POST", &format!("/jobs/{b}/restore"), None).await.0,
        StatusCode::NOT_FOUND
    );

    // running jobs are stopped first; the partial file follows the mode
    let slow_fx = Fixture::start(vec![pattern(2 << 20, 8)], slow(10)).await;
    let c = td.submit(&slow_fx.url("/file?c"), 2).await;
    let running = td
        .wait_job(&c, "partial file", |j| {
            j["resolved"].is_object() && j["progress"]["bytes_done"].as_u64().unwrap_or(0) > 0
        })
        .await;
    let part = running["resolved"]["part_path"]
        .as_str()
        .expect("part")
        .to_owned();
    assert!(std::path::Path::new(&part).exists());
    let (status, out) = td
        .call("DELETE", &format!("/jobs/{c}?mode=trash"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(
        (&out["file"], &out["undoable"]),
        (&json!("trashed"), &json!(false)),
        "a partial file can be trashed but not undone"
    );
    assert!(!std::path::Path::new(&part).exists());
    assert_eq!(trash.count(), 1);

    let d = td.submit(&slow_fx.url("/file?d"), 2).await;
    let running = td
        .wait_job(&d, "partial file", |j| {
            j["resolved"].is_object() && j["progress"]["bytes_done"].as_u64().unwrap_or(0) > 0
        })
        .await;
    let part = running["resolved"]["part_path"]
        .as_str()
        .expect("part")
        .to_owned();
    let (_, out) = td
        .call("DELETE", &format!("/jobs/{d}?mode=permanent"), None)
        .await;
    assert_eq!(out["file"], "deleted");
    assert!(!std::path::Path::new(&part).exists());

    // a paused job's part file too
    let e = td.submit(&slow_fx.url("/file?e"), 2).await;
    td.wait_job(&e, "progress", |j| {
        j["progress"]["bytes_done"].as_u64().unwrap_or(0) > 0
    })
    .await;
    td.call("POST", &format!("/jobs/{e}/pause"), None).await;
    let (_, out) = td
        .call("DELETE", &format!("/jobs/{e}?mode=permanent"), None)
        .await;
    assert_eq!(out["file"], "deleted");
    // only the file kept by the first (list-only) delete is left
    assert_eq!(names(&td.out()), vec!["file".to_owned()]);
    let (_, list) = td.call("GET", "/jobs", None).await;
    assert_eq!(list["jobs"], json!([]));
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_destination_never_corrupts_the_cache() {
    let data = pattern(512 << 10, 6);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let dir = tempfile::tempdir().expect("tmp");
    let td = Td::start_cfg(
        dir,
        cached_config(
            &tempfile::tempdir().expect("t").keep(),
            ndm_engine::CacheMode::On,
        ),
    )
    .await;
    // two jobs, same content: one blob in the cache, two independent destination files
    let a = td.submit(&fx.url("/file?a"), 2).await;
    let a_done = td.wait_state(&a, "done").await;
    let b = td.submit(&fx.url("/file?b"), 2).await;
    let b_done = td.wait_state(&b, "done").await;
    let (pa, pb) = (
        a_done["receipt"]["path"].as_str().expect("a").to_owned(),
        b_done["receipt"]["path"].as_str().expect("b").to_owned(),
    );
    assert_ne!(pa, pb);
    let cache_dir = td
        .daemon
        .as_ref()
        .expect("d")
        .service()
        .store()
        .list_blobs()
        .expect("blobs");
    assert_eq!(cache_dir.len(), 1, "one shared blob");
    let blob = PathBuf::from(&cache_dir[0].path);
    assert!(blob.exists());

    let (_, out) = td
        .call("DELETE", &format!("/jobs/{a}?mode=permanent"), None)
        .await;
    assert_eq!(out["file"], "deleted");
    assert!(!std::path::Path::new(&pa).exists());
    assert_eq!(std::fs::read(&pb).expect("b intact"), data);
    assert_eq!(std::fs::read(&blob).expect("blob intact"), data);

    // the blob still serves a new download without touching the network: of the link that is
    // still in the list, as the deleted one is forgotten altogether
    let gets = fx.log().len();
    let (status, body) = td
        .submit_raw(&td.request(&fx.url("/file?b"), 2), true)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let c = body["job"]["id"].as_str().expect("id").to_owned();
    let c_done = td.wait_state(&c, "done").await;
    assert_eq!(c_done["receipt"]["from_cache"], true);
    assert_eq!(c_done["receipt"]["sha256"], sha256_hex(&data));
    assert!(fx.log().len() <= gets + 2, "at most a HEAD/probe, no body");

    // a cache-only job's "file" is the blob itself: deleting it must keep it
    let mut req = td.request(&fx.url("/file?d"), 2);
    req.dest = ndm_types::Destination::CacheOnly;
    let (status, body) = td.submit_raw(&req, false).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let d = body["job"]["id"].as_str().expect("id").to_owned();
    td.wait_state(&d, "done").await;
    let (_, out) = td
        .call("DELETE", &format!("/jobs/{d}?mode=permanent"), None)
        .await;
    assert_eq!(out["file"], "kept", "{out}");
    assert!(blob.exists(), "the cache keeps its blob");
    assert_eq!(std::fs::read(&blob).expect("blob"), data);
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_an_in_place_destination_drops_its_cache_row() {
    let data = pattern(512 << 10, 7);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let cache_home = tempfile::tempdir().expect("tmp");
    let td = Td::start_cfg(
        tempfile::tempdir().expect("tmp"),
        cached_config(cache_home.path(), ndm_engine::CacheMode::Off),
    )
    .await;
    let svc = td.daemon.as_ref().expect("d").service().clone();
    let a = td.submit(&fx.url("/file?a"), 2).await;
    let a_done = td.wait_state(&a, "done").await;
    let b = td.submit(&fx.url("/file?b"), 2).await;
    let b_done = td.wait_state(&b, "done").await;
    let (pa, pb) = (
        a_done["receipt"]["path"].as_str().expect("a").to_owned(),
        b_done["receipt"]["path"].as_str().expect("b").to_owned(),
    );
    assert_ne!(pa, pb);
    // delete the file the cache indexes (whichever job owns it); the other file survives
    let (_, out) = td
        .call("DELETE", &format!("/jobs/{a}?mode=permanent"), None)
        .await;
    assert_eq!(out["file"], "deleted");
    let (_, out) = td
        .call("DELETE", &format!("/jobs/{b}?mode=permanent"), None)
        .await;
    assert_eq!(out["file"], "deleted");
    assert!(
        svc.store()
            .list_blobs()
            .expect("blobs")
            .iter()
            .all(|r| !r.in_place || std::path::Path::new(&r.path).exists())
    );
    // both files gone; a new download is fetched again and is correct
    let c = td.submit(&fx.url("/file?c"), 2).await;
    let c_done = td.wait_state(&c, "done").await;
    assert_eq!(c_done["receipt"]["sha256"], sha256_hex(&data));
    assert_eq!(
        std::fs::read(c_done["receipt"]["path"].as_str().expect("p")).expect("c"),
        data
    );
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_named_by_two_jobs_is_kept() {
    let data = pattern(256 << 10, 9);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let td = Td::start().await;
    let target = td.out().join("same.bin");
    let mut ids = Vec::new();
    for q in ["x", "y"] {
        let mut req = td.request(&fx.url(&format!("/file?{q}")), 1);
        req.dest = ndm_types::Destination::File {
            path: target.clone(),
        };
        let (status, body) = td.submit_raw(&req, false).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let id = body["job"]["id"].as_str().expect("id").to_owned();
        td.wait_state(&id, "done").await;
        ids.push(id);
    }
    let r0 = td.job(&ids[0]).await["receipt"]["path"].clone();
    let r1 = td.job(&ids[1]).await["receipt"]["path"].clone();
    assert_eq!(r0, r1, "both jobs report the same file");
    let (_, out) = td
        .call("DELETE", &format!("/jobs/{}?mode=permanent", ids[0]), None)
        .await;
    assert_eq!(
        out["file"], "kept",
        "another job still names the file: {out}"
    );
    assert_eq!(std::fs::read(&target).expect("kept"), data);
    // the last job that names it may delete it
    let (_, out) = td
        .call("DELETE", &format!("/jobs/{}?mode=permanent", ids[1]), None)
        .await;
    assert_eq!(out["file"], "deleted");
    assert!(!target.exists());
    td.stop().await;
}

#[tokio::test]
async fn torrent_requests_are_validated_and_never_echo_the_torrent_file() {
    let td = Td::start().await;
    let hash = "c12fe1c06bba254a9dc9f519b335aa7c1367a88a";
    let magnet = format!("magnet:?xt=urn:btih:{hash}");
    let post = |source: Value, dest: Value| {
        json!({"request": {"source": source, "dest": dest, "expect": null, "headers": [],
            "policy": ndm_types::Policy::default(), "client_key": null}, "force": false})
    };
    let dir = json!({"kind": "dir", "path": td.out()});

    // The info-hash must match the magnet link / the file.
    let wrong = "00".repeat(20);
    let (st, body) = td
        .call(
            "POST",
            "/jobs",
            Some(post(
                json!({"kind": "torrent", "info_hash": wrong, "magnet": magnet}),
                dir.clone(),
            )),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    // A torrent needs a folder, not a file name.
    let src = json!({"kind": "torrent", "info_hash": hash, "magnet": magnet});
    let file = json!({"kind": "file", "path": td.out().join("x")});
    let (st, body) = td
        .call("POST", "/jobs", Some(post(src.clone(), file)))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    // Peers are addresses, not names.
    let bad_peer =
        json!({"kind": "torrent", "info_hash": hash, "magnet": magnet, "peers": ["example.com:1"]});
    let (st, _) = td
        .call("POST", "/jobs", Some(post(bad_peer, dir.clone())))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // Neither a magnet link nor a file.
    let none = json!({"kind": "torrent", "info_hash": hash});
    let (st, _) = td
        .call("POST", "/jobs", Some(post(none, dir.clone())))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // A real torrent file is accepted; the view does not carry its bytes.
    let src = ndm_types::Source::torrent_file(
        b"d4:infod4:name1:a6:lengthi3e12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee",
    )
    .expect("source");
    let mut req = JobRequest::to_dir(src, td.out());
    req.policy.priority = -5;
    let (st, body) = td.submit_raw(&req, false).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    assert!(
        body["job"]["request"]["source"].get("metainfo").is_none(),
        "{body}"
    );
    let id = body["job"]["id"].as_str().expect("id").to_owned();
    // Selecting files before the file list is known is a conflict, not a crash.
    let (st, _) = td
        .call(
            "PUT",
            &format!("/jobs/{id}/files"),
            Some(json!({"files": []})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // A plain download has no files to select.
    let (st, _) = td
        .call(
            "PUT",
            &format!("/jobs/{}/files", td.submit("http://127.0.0.1:9/x", 1).await),
            Some(json!({"files": [0]})),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    // Other devices may help with a torrent: asked for when it is added, or later.
    let src = ndm_types::Source::torrent_file(
        b"d4:infod4:name1:b6:lengthi3e12:piece lengthi16384e6:pieces20:bbbbbbbbbbbbbbbbbbbbee",
    )
    .expect("source");
    let mut req = JobRequest::to_dir(src, td.out());
    req.policy.together = Some(ndm_types::Together::default());
    let (st, body) = td.submit_raw(&req, false).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let chosen = &body["job"]["request"]["policy"]["together"];
    assert!(chosen.is_object(), "{body}");
    let id = body["job"]["id"].as_str().expect("id").to_owned();
    for (together, kept) in [(json!(null), false), (json!({}), true)] {
        let path = format!("/jobs/{id}/helpers");
        let body = json!({"together": together});
        let (st, body) = td.call("PUT", &path, Some(body)).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let now = &body["request"]["policy"]["together"];
        assert_eq!(now.is_object(), kept, "{body}");
    }
    td.stop().await;
}

#[tokio::test]
async fn job_limits_are_validated() {
    let fx = Fixture::start(vec![pattern(2 << 20, 74)], slow(20)).await;
    let td = Td::start().await;
    let http = td.submit(&fx.url("/file"), 1).await;
    let put = |id: String, body: serde_json::Value| {
        let td = &td;
        async move {
            td.call("PUT", &format!("/jobs/{id}/limits"), Some(body))
                .await
        }
    };
    // A download cap on an HTTP job is fine and shows in the request's policy.
    let (st, body) = put(http.to_string(), json!({"down_bytes_per_sec": 1000})).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["request"]["policy"]["max_bytes_per_sec"], 1000);
    // Zero, and an upload cap on a job that does not upload, are not.
    let (st, _) = put(http.to_string(), json!({"down_bytes_per_sec": 0})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = put(http.to_string(), json!({"up_bytes_per_sec": 99999})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = put(JobId::new().to_string(), json!({})).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // A torrent's limits have a floor (16 KiB/s) and it says so, also when the job is submitted.
    let magnet = format!("magnet:?xt=urn:btih:{}", "ab".repeat(20));
    let mut req = JobRequest::to_dir(Source::magnet(&magnet).expect("magnet"), td.out());
    req.policy.max_bytes_per_sec = Some(1000);
    let (st, body) = td.submit_raw(&req, false).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("at least 16384"), "{body}");
    req.policy.max_bytes_per_sec = None;
    let (st, body) = td.submit_raw(&req, false).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let tid = body["job"]["id"].as_str().expect("id").to_owned();
    let (st, body) = put(tid.clone(), json!({"down_bytes_per_sec": 1000})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("at least 16384"), "{body}");
    // (This daemon has no BitTorrent driver, so the job has already failed: its limits are final.)
    let (st, _) = put(
        tid,
        json!({"down_bytes_per_sec": 65536, "up_bytes_per_sec": 32768}),
    )
    .await;
    assert!(st == StatusCode::CONFLICT || st == StatusCode::OK, "{st}");
    td.stop().await;
}

#[tokio::test]
async fn a_v2_only_torrent_is_refused_in_words() {
    let td = Td::start().await;
    let magnet = format!("magnet:?xt=urn:btmh:1220{}", "ab".repeat(32));
    let (st, body) = td
        .call(
            "POST",
            "/torrents/inspect",
            Some(json!({"source": {"kind": "torrent", "info_hash": "ab".repeat(20), "magnet": magnet}})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.to_string()
            .contains("This torrent uses BitTorrent v2 only, which NDM can't download yet."),
        "{body}"
    );
    td.stop().await;
}

#[tokio::test]
async fn torrent_settings_are_validated_and_persist() {
    let td = Td::start().await;
    let (_, mut s) = td.call("GET", "/settings", None).await;
    assert!(
        s["torrent"]["seed"]["ratio_percent"].is_null(),
        "stop at once by default: {s}"
    );
    s["torrent"]["seed"]["ratio_percent"] = json!(0);
    assert_eq!(
        td.call("PUT", "/settings", Some(s.clone())).await.0,
        StatusCode::BAD_REQUEST
    );
    s["torrent"]["seed"]["ratio_percent"] = json!(150);
    s["torrent"]["upload_limit_bps"] = json!(10);
    assert_eq!(
        td.call("PUT", "/settings", Some(s.clone())).await.0,
        StatusCode::BAD_REQUEST
    );
    s["torrent"]["upload_limit_bps"] = json!(50_000);
    assert_eq!(td.call("PUT", "/settings", Some(s)).await.0, StatusCode::OK);
    let dir = td.stop().await;
    let td = Td::start_in(dir).await;
    let (_, s) = td.call("GET", "/settings", None).await;
    assert_eq!(s["torrent"]["seed"]["ratio_percent"], 150);
    assert_eq!(s["torrent"]["upload_limit_bps"], 50_000);
    td.stop().await;
}

#[tokio::test]
async fn check_settings_default_on_validate_and_persist() {
    let td = Td::start().await;
    let (_, mut s) = td.call("GET", "/settings", None).await;
    assert_eq!(
        s["checks"],
        json!({"site_manifest": true, "checksum_files": true, "compute_hashes": false}),
        "{s}"
    );
    s["checks"]["site_manifest"] = json!(false);
    s["checks"]["compute_hashes"] = json!(true);
    assert_eq!(td.call("PUT", "/settings", Some(s)).await.0, StatusCode::OK);
    let dir = td.stop().await;
    let td = Td::start_in(dir).await;
    let (_, s) = td.call("GET", "/settings", None).await;
    assert_eq!(
        s["checks"],
        json!({"site_manifest": false, "checksum_files": true, "compute_hashes": true})
    );
    // Settings written before the checks existed read as the defaults.
    let (_, mut old) = td.call("GET", "/settings", None).await;
    old.as_object_mut().expect("object").remove("checks");
    let (status, back) = td.call("PUT", "/settings", Some(old)).await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(back["checks"]["site_manifest"], true, "{back}");
    assert_eq!(back["update_yt_dlp"], true, "{back}");
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verify_endpoint_runs_both_file_checks() {
    use axum::routing::get;
    use ndm_publisher::{SigningKeys, sign_manifest};
    let data = pattern(200_000, 91);
    let site_key = SigningKeys::generate().expect("key");
    let manifest = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let sums = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let extra = axum::Router::new()
        .route(
            "/.well-known/ndm-manifest.json",
            get({
                let m = manifest.clone();
                move || {
                    let m = m.clone();
                    async move {
                        let b = m.lock().expect("lock").clone();
                        if b.is_empty() {
                            (StatusCode::NOT_FOUND, b)
                        } else {
                            (StatusCode::OK, b)
                        }
                    }
                }
            }),
        )
        .route(
            "/file.sha256",
            get({
                let s = sums.clone();
                move || {
                    let s = s.clone();
                    async move {
                        let b = s.lock().expect("lock").clone();
                        if b.is_empty() {
                            (StatusCode::NOT_FOUND, b)
                        } else {
                            (StatusCode::OK, b)
                        }
                    }
                }
            }),
        );
    let fx = Fixture::start_with_routes(vec![data.clone()], Behavior::default(), extra).await;

    // A download over plain http is not checked in production: there is nothing to
    // check it with, and the endpoint says so.
    let off = Td::start().await;
    let id = off.submit(&fx.url("/file"), 2).await;
    let done = off.wait_state(&id, "done").await;
    assert!(done["receipt"].get("publisher").is_none(), "{done}");
    let (status, body) = off.call("POST", &format!("/jobs/{id}/verify"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("https"),
        "{body}"
    );
    off.stop().await;

    // With the test switch for plain http: the manifest the site signs.
    let domain = fx.addr.to_string();
    let now = ndm_publisher::system_now();
    let signed = |serial: u64, key: &SigningKeys| {
        serde_json::to_vec(
            &sign_manifest(
                &json!({"schema": "ndm-manifest/1",
                        "publisher": {"name": "Test Site", "domain": domain},
                        "serial": serial, "issued_at": now - 60, "expires_at": now + 86_400,
                        "files": [{"path": "/file", "size": data.len(), "sha256": sha256_hex(&data),
                                   "blake3": hex::encode(blake3::hash(&data).as_bytes())}]}),
                key,
                None,
            )
            .expect("manifest"),
        )
        .expect("json")
    };
    *manifest.lock().expect("lock") = signed(1, &site_key);
    let mut engine = test_config();
    engine.file_checks.allow_insecure_http = true;
    let td = Td::start_cfg(tempfile::tempdir().expect("tmp"), engine).await;
    let id = td.submit(&fx.url("/file"), 2).await;
    // The job is stored as done before the check finishes (the check runs after the
    // final verify), so wait for the receipt to carry it.
    let done = td
        .wait_job(&id, "done with a file check", |j| {
            j["state"]["state"] == "done" && !j["receipt"]["publisher"].is_null()
        })
        .await;
    assert_eq!(
        done["receipt"]["publisher"]["status"], "site_signed",
        "{done}"
    );
    assert_eq!(done["receipt"]["publisher"]["domain"], json!(domain));

    // `verify` re-checks and answers with the job; a checksum file beside it that
    // lists another digest turns the answer into a mismatch.
    let (status, again) = td.call("POST", &format!("/jobs/{id}/verify"), None).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["receipt"]["publisher"]["status"], "site_signed");
    *sums.lock().expect("lock") = format!("{}  file\n", "1".repeat(64));
    let (_, again) = td.call("POST", &format!("/jobs/{id}/verify"), None).await;
    assert_eq!(
        again["receipt"]["publisher"]["status"], "mismatch",
        "{again}"
    );
    assert_eq!(again["receipt"]["publisher"]["source"], "checksum_file");

    // The site's key changes without a handover: reported, then trusted on request.
    let new_key = SigningKeys::generate().expect("key");
    let new_id = new_key.public().expect("pk").key_id();
    *sums.lock().expect("lock") = String::new();
    *manifest.lock().expect("lock") = signed(2, &new_key);
    let (_, changed) = td.call("POST", &format!("/jobs/{id}/verify"), None).await;
    assert_eq!(
        changed["receipt"]["publisher"]["status"], "key_changed",
        "{changed}"
    );
    assert_eq!(changed["receipt"]["publisher"]["new_key_id"], json!(new_id));
    let (status, trusted) = td
        .call(
            "POST",
            &format!("/jobs/{id}/verify?trust_new_key={new_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{trusted}");
    assert_eq!(trusted["receipt"]["publisher"]["status"], "site_signed");
    assert_eq!(trusted["receipt"]["publisher"]["key_id"], json!(new_id));

    // Switching both checks off in the settings makes `verify` say so.
    let (_, mut s) = td.call("GET", "/settings", None).await;
    s["checks"] = json!({"site_manifest": false, "checksum_files": false});
    assert_eq!(td.call("PUT", "/settings", Some(s)).await.0, StatusCode::OK);
    let (status, body) = td.call("POST", &format!("/jobs/{id}/verify"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("switched off"),
        "{body}"
    );
    let (status, _) = td
        .call(
            "POST",
            "/jobs/00000000-0000-0000-0000-000000000000/verify",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    td.stop().await;
}

// ---- agents: what their tokens may do ------------------------------------------

impl Td {
    /// An agent with `limits`: its token id and token.
    async fn agent(&self, limits: Value) -> (String, String) {
        let body = json!({"name": "bot", "scope": "agent", "limits": limits});
        let (s, v) = self.call("POST", "/tokens", Some(body)).await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        let text = |v: &Value| v.as_str().expect("text").to_owned();
        (text(&v["info"]["id"]), text(&v["token"]))
    }

    async fn submit_as(&self, token: &str, req: &JobRequest) -> (StatusCode, Value) {
        let body = json!({"request": serde_json::to_value(req).expect("req")});
        self.call_as(Some(token), "POST", "/jobs", Some(body)).await
    }
}

/// Every endpoint of the published API is tried. One added later is closed to agents
/// until someone opens it on purpose, here and in `agent::need`.
#[tokio::test]
async fn agents_reach_only_the_endpoints_meant_for_them() {
    let td = Td::start().await;
    let (_, bot) = td.agent(json!({})).await;
    let (_, api) = td.call("GET", "/openapi.json", None).await;
    let mut open = Vec::new();
    for (path, methods) in api["paths"].as_object().expect("paths") {
        if path == "/version" {
            continue;
        }
        for method in methods.as_object().expect("methods").keys() {
            let method = method.to_uppercase();
            let at = path.replace("{id}", &JobId::new().to_string());
            let r = send(&td.paths, &method, &at, Some(&bot), Some(json!({})), None).await;
            if r.status() == StatusCode::FORBIDDEN {
                assert!(!path.starts_with("/me"), "{method} {path}");
            } else {
                open.push(format!("{method} {path}"));
            }
        }
    }
    open.sort();
    assert_eq!(
        open,
        [
            // Empty for an agent that may use no device; the rest under it is closed then.
            "GET /devices",
            "GET /jobs",
            "GET /jobs/{id}",
            "GET /me",
            "POST /jobs",
            "POST /jobs/{id}/cancel",
            "POST /jobs/{id}/pause",
            "POST /jobs/{id}/resume",
            "POST /jobs/{id}/verify",
            // Held to the agent's sites inside, like the download itself.
            "POST /videos/inspect",
        ]
    );
    // It cannot loosen its own limits.
    let (id, _) = td.agent(json!({})).await;
    let (s, _) = td
        .call_as(
            Some(&bot),
            "PUT",
            &format!("/tokens/{id}/limits"),
            Some(json!({})),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_see_and_control_only_their_own_downloads() {
    let fx = Fixture::start(vec![pattern(100_000, 71)], Behavior::default()).await;
    let td = Td::start().await;
    let (_, bot) = td.agent(json!({})).await;
    let (_, other) = td.agent(json!({})).await;
    let mine = td.submit(&fx.url("/file?mine"), 1).await;
    let shared = td.request(&fx.url("/file?shared"), 1);
    let theirs = td.submit(&fx.url("/file?shared"), 1).await;
    let (s, own) = td
        .submit_as(&bot, &td.request(&fx.url("/file?own"), 1))
        .await;
    assert_eq!(s, StatusCode::CREATED);
    let own = own["job"]["id"].as_str().expect("id").to_owned();

    // Asked for again by the agent: it may look, but the job stays the person's.
    let (s, again) = td.submit_as(&bot, &shared).await;
    assert_eq!((s, &again["job"]["id"]), (StatusCode::OK, &json!(theirs)));

    let ids = |v: &Value| -> Vec<String> {
        let jobs = v["jobs"].as_array().expect("jobs").iter();
        jobs.map(|j| j["id"].as_str().expect("id").to_owned())
            .collect()
    };
    let (_, seen) = td.call_as(Some(&bot), "GET", "/jobs", None).await;
    let mut seen = ids(&seen);
    seen.sort();
    let mut want = vec![own.clone(), theirs.clone()];
    want.sort();
    assert_eq!(seen, want);
    assert!(ids(&td.call_as(Some(&other), "GET", "/jobs", None).await.1).is_empty());
    assert_eq!(ids(&td.call("GET", "/jobs", None).await.1).len(), 3);

    for (job, get, cancel) in [
        (&mine, StatusCode::NOT_FOUND, StatusCode::NOT_FOUND),
        (&theirs, StatusCode::OK, StatusCode::FORBIDDEN),
    ] {
        let (s, _) = td
            .call_as(Some(&bot), "GET", &format!("/jobs/{job}"), None)
            .await;
        assert_eq!(s, get);
        for act in ["cancel", "pause", "resume"] {
            let at = format!("/jobs/{job}/{act}");
            assert_eq!(
                td.call_as(Some(&bot), "POST", &at, None).await.0,
                cancel,
                "{act}"
            );
        }
    }
    // Trusting a site's new key is for people, on its own job too.
    let at = format!("/jobs/{own}/verify?trust_new_key=x");
    assert_eq!(
        td.call_as(Some(&bot), "POST", &at, None).await.0,
        StatusCode::FORBIDDEN
    );
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_limits_hold_against_direct_api_calls() {
    let data = pattern(200_000, 72);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let td = Td::start().await;
    std::fs::create_dir_all(td.out()).expect("dir");
    let (id, bot) = td
        .agent(json!({"folders": [td.out()], "hosts": ["127.0.0.1"], "max_bytes": 150_000}))
        .await;
    let refused = |(s, v): (StatusCode, Value), says: &str| {
        let m = v["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(s == StatusCode::FORBIDDEN && m.contains(says), "{s} {v}");
    };
    let good = td.request(&fx.url("/file"), 2);

    let mut r = good.clone();
    r.dest = ndm_types::Destination::Dir {
        path: td.dir.path().join("x"),
    };
    refused(td.submit_as(&bot, &r).await, "may not save");
    r.dest = ndm_types::Destination::Dir {
        path: td.out().join("../x"),
    };
    refused(td.submit_as(&bot, &r).await, "may not save");
    let port = fx.addr.port();
    for url in [
        format!("http://localhost:{port}/file"),
        format!("http://127.0.0.1@evil.example:{port}/f"),
    ] {
        refused(
            td.submit_as(&bot, &td.request(&url, 1)).await,
            "may not download",
        );
    }
    r = good.clone();
    r.mirrors = vec!["https://evil.example/file".parse().expect("url")];
    refused(td.submit_as(&bot, &r).await, "evil.example");

    // Size: announced, and only found out on the way; asking for more does not help.
    let failed = |j: &Value| {
        let e = j["state"]["detail"]["message"].as_str().unwrap_or_default();
        assert!(e.contains("150000"), "{j}");
    };
    r = good.clone();
    r.policy.max_file_bytes = Some(u64::MAX);
    let (_, v) = td.submit_as(&bot, &r).await;
    let big = v["job"]["id"].as_str().expect("id").to_owned();
    failed(&td.wait_state(&big, "failed").await);
    fx.set(|b| b.no_length = true);
    let (_, v) = td
        .submit_as(&bot, &td.request(&fx.url("/file?unknown"), 1))
        .await;
    failed(
        &td.wait_state(v["job"]["id"].as_str().expect("id"), "failed")
            .await,
    );
    assert_eq!(
        std::fs::read_dir(td.out()).expect("dir").count(),
        0,
        "nothing left behind"
    );
    fx.set(|b| b.no_length = false);

    // Limits set later hold for the next request and for a resume; bad ones are refused.
    let at = format!("/tokens/{id}/limits");
    let (s, _) = td
        .call("PUT", &at, Some(json!({"hosts": ["https://x"]})))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = td
        .call("PUT", &at, Some(json!({"hosts": ["example.org"]})))
        .await;
    assert_eq!(s, StatusCode::OK);
    let resume = format!("/jobs/{big}/resume");
    refused(
        td.call_as(Some(&bot), "POST", &resume, None).await,
        "example.org",
    );
    let (_, me) = td.call_as(Some(&bot), "GET", "/me", None).await;
    assert_eq!(me["limits"]["hosts"], json!(["example.org"]));

    // They survive a restart of the daemon, and the person has none.
    let dir = td.stop().await;
    let td = Td::start_in(dir).await;
    refused(td.submit_as(&bot, &good).await, "example.org");
    let (s, _) = td.submit_raw(&good, true).await;
    assert_eq!(s, StatusCode::CREATED);
    td.stop().await;
}

/// A download a person started is not changed by an agent asking for it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_asking_again_keeps_the_persons_schedule() {
    let fx = Fixture::start(vec![pattern(100_000, 73)], slow(200)).await;
    let td = Td::start().await;
    let (_, bot) = td.agent(json!({})).await;
    let req = td.request(&fx.url("/file"), 1);
    let theirs = td.submit(&fx.url("/file"), 1).await;
    td.call("POST", &format!("/jobs/{theirs}/pause"), None)
        .await;
    let later = json!({"start_at_ms": 4_000_000_000_000_i64});
    let body = json!({"request": req, "automation": later});
    let (s, v) = td
        .call_as(Some(&bot), "POST", "/jobs", Some(body.clone()))
        .await;
    assert_eq!((s, &v["job"]["id"]), (StatusCode::OK, &json!(theirs)));
    assert!(td.job(&theirs).await["automation"].is_null());

    // On its own download the schedule applies.
    let req = td.request(&fx.url("/file?own"), 1);
    let (_, v) = td.submit_as(&bot, &req).await;
    let own = v["job"]["id"].as_str().expect("id").to_owned();
    td.call_as(Some(&bot), "POST", &format!("/jobs/{own}/pause"), None)
        .await;
    let body = json!({"request": req, "automation": later});
    td.call_as(Some(&bot), "POST", "/jobs", Some(body)).await;
    assert!(td.job(&own).await["automation"].is_object());
    td.stop().await;
}

/// Nor is a person's finished torrent started again for more files, and for the agent's
/// own the size limit holds for all of them together.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_adds_files_only_to_its_own_torrent_and_within_its_size() {
    use ndm_torrent::{
        AddRequest, Phase, TorrentConfig, TorrentDriver, TorrentSession, TorrentSource,
    };

    let tmp = tempfile::tempdir().expect("tmp");
    let pack = tmp.path().join("seed/pack");
    std::fs::create_dir_all(&pack).expect("dirs");
    std::fs::write(pack.join("a.bin"), pattern(100_000, 74)).expect("a");
    std::fs::write(pack.join("b.bin"), pattern(100_000, 75)).expect("b");
    let (torrent, hash) = ndm_torrent::create_torrent_file(&pack, Some(16384))
        .await
        .expect("create");
    let seeder = TorrentSession::new(TorrentConfig::local(tmp.path().join("state")))
        .await
        .expect("seeder");
    seeder
        .add(&AddRequest {
            source: TorrentSource::File(torrent.clone()),
            output_dir: tmp.path().join("seed"),
            only_files: None,
            peers: Vec::new(),
            metadata_timeout: Duration::from_secs(10),
            limits: ndm_torrent::Limits::default(),
        })
        .await
        .expect("seed");
    for _ in 0..200 {
        if seeder.status(&hash).await.expect("status").phase == Phase::Finished {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let peer = seeder.listen_addr().expect("addr").to_string();

    let td = Td::start().await;
    let (_, bot) = td.agent(json!({"max_bytes": 150_000})).await;
    let request = |dir: &str, files: Option<Vec<u32>>| {
        let mut source = Source::torrent_file(&torrent).expect("source");
        if let Source::Torrent { select, peers, .. } = &mut source {
            *select = files;
            peers.push(peer.clone());
        }
        JobRequest::to_dir(source, td.dir.path().join(dir))
    };
    let id = |v: &Value| v["job"]["id"].as_str().expect("id").to_owned();
    let (s, v) = td
        .submit_raw(&request("theirs", Some(vec![0])), false)
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let theirs = id(&v);
    td.wait_state(&theirs, "done").await;
    let (s, v) = td.submit_as(&bot, &request("theirs", None)).await;
    assert_eq!((s, id(&v)), (StatusCode::OK, theirs.clone()), "{v}");
    assert_eq!(td.job(&theirs).await["state"]["state"], "done");

    let (s, v) = td.submit_as(&bot, &request("own", Some(vec![0]))).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let own = id(&v);
    td.wait_state(&own, "done").await;
    let (s, v) = td.submit_as(&bot, &request("own", None)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert_eq!(td.job(&own).await["state"]["state"], "done");
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tightened_size_limit_holds_on_resume() {
    let fx = Fixture::start(vec![pattern(400_000, 76)], slow(200)).await;
    let td = Td::start().await;
    let (agent, bot) = td.agent(json!({})).await;
    let (_, v) = td.submit_as(&bot, &td.request(&fx.url("/file"), 1)).await;
    let id = v["job"]["id"].as_str().expect("id").to_owned();
    td.wait_job(&id, "a size", |j| j["resolved"]["size"] == 400_000)
        .await;
    td.call("POST", &format!("/jobs/{id}/pause"), None).await;
    let limits = format!("/tokens/{agent}/limits");
    let resume = format!("/jobs/{id}/resume");

    td.call("PUT", &limits, Some(json!({"max_bytes": 100_000})))
        .await;
    let (s, v) = td.call_as(Some(&bot), "POST", &resume, None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    // One it still fits in is kept with the job, for the engine to hold to.
    td.call("PUT", &limits, Some(json!({"max_bytes": 500_000})))
        .await;
    let (s, v) = td.call_as(Some(&bot), "POST", &resume, None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        td.job(&id).await["request"]["policy"]["max_file_bytes"],
        500_000
    );
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_browser_token_changes_no_settings_and_deletes_only_its_own_files() {
    let fx = Fixture::start(vec![pattern(50_000, 77)], Behavior::default()).await;
    let td = Td::start().await;
    let body = json!({"name": "browser extension", "scope": "browser"});
    let (_, v) = td.call("POST", "/tokens", Some(body)).await;
    let browser = v["token"].as_str().expect("token").to_owned();
    let as_browser = |method: &'static str, path: String, body| {
        let (td, browser) = (&td, browser.clone());
        async move { td.call_as(Some(&browser), method, &path, body).await }
    };

    let (s, settings) = as_browser("GET", "/settings".into(), None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = as_browser("PUT", "/settings".into(), Some(settings)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    let theirs = td.submit(&fx.url("/file?theirs"), 1).await;
    td.wait_state(&theirs, "done").await;
    let req = td.request(&fx.url("/file?mine"), 1);
    let body = json!({"request": req});
    let (_, v) = as_browser("POST", "/jobs".into(), Some(body)).await;
    let mine = v["job"]["id"].as_str().expect("id").to_owned();
    td.wait_state(&mine, "done").await;
    for mode in ["permanent", "trash"] {
        let (s, v) = as_browser("DELETE", format!("/jobs/{theirs}?mode={mode}"), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    }
    let (s, v) = as_browser("DELETE", format!("/jobs/{theirs}?mode=list_only"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = as_browser("DELETE", format!("/jobs/{mine}?mode=permanent"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    td.stop().await;
}

// ---- playing while it downloads -------------------------------------------------

/// What a media player does: one GET, with a range, on the link. Status and body.
async fn player_get(url: &str, range: &str) -> (u16, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let rest = url.strip_prefix("http://").expect("http");
    let (host, path) = rest.split_once('/').expect("path");
    let mut s = tokio::net::TcpStream::connect(host).await.expect("connect");
    let req = format!(
        "GET /{path} HTTP/1.1\r\nHost: {host}\r\nRange: bytes={range}\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.expect("write");
    let mut all = Vec::new();
    s.read_to_end(&mut all).await.expect("read");
    let at = all.windows(4).position(|w| w == b"\r\n\r\n").expect("head");
    let status = String::from_utf8_lossy(&all[9..12])
        .parse()
        .expect("status");
    (status, all.split_off(at + 4))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_video_plays_while_it_downloads() {
    const LEN: usize = 6 << 20;
    let data = pattern(LEN, 81);
    // 16 KiB every 20 ms on each of two connections: about four seconds in all.
    let slow = Behavior {
        chunk_delay: Duration::from_millis(20),
        content_disposition: Some("attachment; filename=\"film one.mkv\"".into()),
        ..Behavior::default()
    };
    let fx = Fixture::start(vec![data.clone()], slow).await;
    let td = Td::start().await;
    let id = td.submit(&fx.url("/file"), 2).await;
    td.wait_job(&id, "running", |j| {
        j["progress"]["bytes_done"].as_u64() > Some(0)
    })
    .await;
    // Not asked for when it was added: playing it is asking.
    assert!(td.job(&id).await["request"]["policy"]["play_early"].is_null());
    let at = format!("/jobs/{id}/play");
    let (s, l) = td.call("POST", &at, Some(json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{l}");
    assert_eq!(td.job(&id).await["request"]["policy"]["play_early"], true);
    assert_eq!(l["media_type"], "video/x-matroska");
    let url = l["url"].as_str().expect("url").to_owned();
    assert!(
        url.starts_with("http://127.0.0.1:") && url.ends_with("/film%20one.mkv"),
        "{url}"
    );
    assert_eq!(
        td.call("POST", &at, Some(json!({}))).await.1["url"],
        url,
        "the same link"
    );

    // The start, the end (where players look for the index) and a jump to the middle,
    // all long before the download is through.
    let mid = LEN / 2 + 12_345;
    for (range, want) in [
        ("0-99999".to_owned(), &data[..100_000]),
        ("-5000".to_owned(), &data[LEN - 5000..]),
        (format!("{mid}-{}", mid + 49_999), &data[mid..mid + 50_000]),
    ] {
        let (status, got) = player_get(&url, &range).await;
        assert_eq!(status, 206);
        assert!(got == want, "{range}: {} bytes", got.len());
    }
    let j = td.job(&id).await;
    assert_ne!(j["state"]["state"], "done", "too fast to prove anything");

    // One long read goes on over the end of the download and the move of the file.
    let (status, got) = player_get(&url, "0-").await;
    assert_eq!(status, 206);
    assert!(got == data, "{} bytes", got.len());
    td.wait_state(&id, "done").await;
    assert_eq!(player_get(&url, "10-19").await.1, &data[10..20]);
    assert_eq!(player_get(&url, "99999999-").await.0, 416);

    // The secret is what lets one in.
    let secret = url.split('/').nth(3).expect("secret");
    let other = url.replace(secret, &"0".repeat(secret.len()));
    assert_eq!(player_get(&other, "0-9").await.0, 404);
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_cannot_be_played_says_why() {
    let fx = Fixture::start(vec![pattern(100_000, 82)], Behavior::default()).await;
    let td = Td::start().await;
    let id = td.submit(&fx.url("/file"), 1).await;
    td.wait_state(&id, "done").await;
    let (s, v) = td
        .call("POST", &format!("/jobs/{id}/play"), Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(v.to_string().contains("not a video"), "{v}");

    // A server that ignores ranges: said as what it is.
    let deaf = Behavior {
        ignore_range: true,
        chunk_delay: Duration::from_millis(100),
        content_disposition: Some("attachment; filename=\"film.mkv\"".into()),
        ..Behavior::default()
    };
    let fx = Fixture::start(vec![pattern(1 << 20, 83)], deaf).await;
    let id = td.submit(&fx.url("/file"), 4).await;
    td.wait_job(&id, "running", |j| {
        j["progress"]["bytes_done"].as_u64() > Some(0)
    })
    .await;
    assert_eq!(td.job(&id).await["resolved"]["accepts_ranges"], false);
    let (s, v) = td
        .call("POST", &format!("/jobs/{id}/play"), Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(v.to_string().contains("cannot send parts"), "{v}");
    td.stop().await;
}

/// The tick can be set and taken away on a running download; nothing is fetched twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn playing_early_can_be_switched_while_it_runs() {
    let data = pattern(4 << 20, 84);
    let slow = Behavior {
        chunk_delay: Duration::from_millis(15),
        content_disposition: Some("attachment; filename=\"film.mkv\"".into()),
        ..Behavior::default()
    };
    let fx = Fixture::start(vec![data.clone()], slow).await;
    let td = Td::start().await;
    let id = td.submit(&fx.url("/file"), 4).await;
    td.wait_job(&id, "running", |j| {
        j["progress"]["bytes_done"].as_u64() > Some(200_000)
    })
    .await;
    let at = format!("/jobs/{id}/play-early");
    for on in [true, false, true] {
        let (s, j) = td.call("PUT", &at, Some(json!({"on": on}))).await;
        assert_eq!(s, StatusCode::OK, "{j}");
        assert_eq!(
            j["request"]["policy"]["play_early"]
                .as_bool()
                .unwrap_or(false),
            on
        );
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let j = td.wait_state(&id, "done").await;
    let path = j["receipt"]["path"].as_str().expect("path");
    assert!(std::fs::read(path).expect("file") == data);
    let fetched = j["receipt"]["bytes_downloaded"].as_u64().expect("bytes");
    assert!(fetched < data.len() as u64 * 11 / 10, "{fetched}");
    assert_eq!(
        td.call("PUT", &at, Some(json!({"on": true}))).await.0,
        StatusCode::CONFLICT
    );
    td.stop().await;
}

// ---- a service alone, as the phone runs it: no daemon, no socket ----------------

async fn wait_view(svc: &JobService, id: JobId, ok: impl Fn(&JobView) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let v = svc.get(id).expect("job");
        if ok(&v) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out: {v:?}");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

/// No network stops the service: its jobs go back to the queue, as far as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_download_still_shows_how_far_it_got() {
    let fx = Fixture::start(vec![pattern(3 << 20, 85)], slow(10)).await;
    let dir = tempfile::tempdir().expect("tmp");
    let store = Store::open(&dir.path().join("ndm.db")).expect("store");
    let engine = ndm_engine::Engine::new(test_config(), store).expect("engine");
    let svc = JobService::start(engine, ndm_api::EventBus::default()).expect("service");
    let request = |url: &str| common::request(url, &dir.path().join("out"), 2);
    let started = svc.submit(request(&fx.url("/file")), false).await;
    let id = started.expect("submit").job.id;
    wait_view(&svc, id, |v| v.progress.bytes_done > 200_000).await;
    svc.shutdown().await;

    let v = svc.get(id).expect("job");
    assert_eq!(v.state, JobState::Queued);
    assert!(v.progress.bytes_done > 0, "{:?}", v.progress);
    let in_parts: u64 = v.progress.parts.iter().map(|p| p.done).sum();
    assert_eq!(in_parts, v.progress.bytes_done);

    // One that never started has nothing to show.
    let later = svc.submit(request(&fx.url("/file?later")), false).await;
    let v = later.expect("submit").job;
    assert_eq!(v.state, JobState::Queued);
    assert_eq!(v.progress.bytes_done, 0);
    assert!(v.progress.parts.is_empty());
}

// ---- playing a video in pieces while it arrives -----------------------------------

const PIECES: usize = 4;
const PIECE: usize = 40_000;

/// A small HLS site: `open` says how many pieces are sent (requests for the others
/// wait), and the piece that is `gone` is "not found".
struct PieceSite {
    url: String,
    open: tokio::sync::watch::Sender<usize>,
    gone: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The whole video.
    data: Vec<u8>,
}

async fn piece_site(open: usize) -> PieceSite {
    use axum::extract::{Path, State};
    use axum::response::IntoResponse;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut data = pattern(PIECES * PIECE, 90);
    for n in 0..PIECES {
        data[n * PIECE] = 0x47;
    }
    let (open, seen) = tokio::sync::watch::channel(open);
    let gone = Arc::new(AtomicUsize::new(usize::MAX));
    let state = (Arc::new(data.clone()), seen, Arc::clone(&gone));
    type Shared = (
        Arc<Vec<u8>>,
        tokio::sync::watch::Receiver<usize>,
        Arc<AtomicUsize>,
    );
    let serve = async |Path(name): Path<String>, State((data, mut open, gone)): State<Shared>| {
        if name == "index.m3u8" {
            let pieces: String = (0..PIECES).map(|n| format!("#EXTINF:2,\n{n}\n")).collect();
            return format!("#EXTM3U\n{pieces}#EXT-X-ENDLIST\n").into_response();
        }
        let n: usize = name.parse().expect("piece");
        let _ = open.wait_for(|&open| open > n).await;
        if gone.load(Ordering::SeqCst) == n {
            return StatusCode::NOT_FOUND.into_response();
        }
        data[n * PIECE..(n + 1) * PIECE].to_vec().into_response()
    };
    let app = axum::Router::new()
        .route("/film/{name}", axum::routing::get(serve))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!(
        "http://{}/film/index.m3u8",
        listener.local_addr().expect("addr")
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    PieceSite {
        url,
        open,
        gone,
        data,
    }
}

/// A player's request whose answer is read as it comes.
async fn player_open(url: &str, method: &str, range: Option<&str>) -> hyper::Response<Incoming> {
    let rest = url.strip_prefix("http://").expect("http");
    let (host, path) = rest.split_once('/').expect("path");
    let io = tokio::net::TcpStream::connect(host).await.expect("connect");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .expect("handshake");
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut b = Request::builder()
        .method(method)
        .uri(format!("/{path}"))
        .header("host", host);
    if let Some(r) = range {
        b = b.header("range", r);
    }
    sender
        .send_request(b.body(Full::<Bytes>::default()).expect("request"))
        .await
        .expect("response")
}

/// Read until `len` bytes are there.
async fn read_some(body: &mut Incoming, len: usize) -> Vec<u8> {
    let mut got = Vec::new();
    while got.len() < len {
        let frame = tokio::time::timeout(Duration::from_secs(20), body.frame())
            .await
            .expect("in time")
            .expect("more")
            .expect("frame");
        got.extend_from_slice(frame.data_ref().expect("data"));
    }
    got
}

/// The rest of the answer; `None` if the connection was cut off.
async fn read_rest(body: Incoming) -> Option<Vec<u8>> {
    let read = tokio::time::timeout(Duration::from_secs(20), body.collect())
        .await
        .expect("in time");
    read.ok().map(|b| b.to_bytes().to_vec())
}

async fn submit_video(td: &Td, site: &PieceSite) -> String {
    let source = Source::hls(&site.url, None).expect("source");
    let mut req = JobRequest::to_dir(source, td.out());
    req.policy.connections = 2;
    let (status, body) = td.submit_raw(&req, false).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["job"]["id"].as_str().expect("id").to_owned()
}

/// Wait for `n` pieces, then ask for the link.
async fn play_after(td: &Td, id: &str, n: usize) -> String {
    td.wait_job(id, "pieces", |j| {
        j["progress"]["bytes_done"].as_u64() == Some((n * PIECE) as u64)
    })
    .await;
    let (s, l) = td
        .call("POST", &format!("/jobs/{id}/play"), Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::OK, "{l}");
    assert_eq!(l["media_type"], "video/mp2t", "{l}");
    l["url"].as_str().expect("url").to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_video_in_pieces_plays_while_it_downloads() {
    let td = Td::start().await;
    let site = piece_site(2).await;
    let id = submit_video(&td, &site).await;
    let url = play_after(&td, &id, 2).await;
    assert!(td.job(&id).await["request"]["policy"]["play_early"].is_null());

    // Everything from the start: no length, and it goes on as the file grows.
    let mut whole = Vec::new();
    for range in [None, Some("bytes=0-")] {
        let resp = player_open(&url, "GET", range).await;
        assert_eq!(resp.status(), StatusCode::OK, "{range:?}");
        assert!(!resp.headers().contains_key("content-length"));
        assert_eq!(resp.headers()["accept-ranges"], "none");
        let mut body = resp.into_body();
        let got = read_some(&mut body, 2 * PIECE).await;
        assert!(got == site.data[..2 * PIECE]);
        whole.push((got, body));
    }
    let head = player_open(&url, "HEAD", None).await;
    assert_eq!(head.status(), StatusCode::OK);
    assert!(!head.headers().contains_key("content-length"));

    // Parts of what is there, the size not known.
    for (range, from, to) in [
        ("bytes=0-1", 0, 2),
        ("bytes=100-199", 100, 200),
        ("bytes=100-", 100, 2 * PIECE),
        ("bytes=100-9999999", 100, 2 * PIECE),
    ] {
        let resp = player_open(&url, "GET", Some(range)).await;
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(
            resp.headers()["content-range"],
            format!("bytes {from}-{}/*", to - 1).as_str()
        );
        assert_eq!(resp.headers()["accept-ranges"], "bytes");
        let got = read_rest(resp.into_body()).await.expect("whole");
        assert!(got == site.data[from..to], "{range}");
    }

    // A start that is not there yet is waited for.
    let at = 2 * PIECE + 10;
    let ahead = {
        let url = url.clone();
        tokio::spawn(async move {
            let resp = player_open(&url, "GET", Some(&format!("bytes={at}-{}", at + 9))).await;
            (resp.status(), read_rest(resp.into_body()).await)
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!ahead.is_finished());
    site.open.send(3).expect("open");
    let (status, got) = ahead.await.expect("task");
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(got.expect("whole"), site.data[at..at + 10]);

    // The running answers go on over the end of the download and the move of the file.
    site.open.send(PIECES).expect("open");
    td.wait_state(&id, "done").await;
    for (mut got, body) in whole {
        got.extend(read_rest(body).await.expect("to the end"));
        assert!(got == site.data, "{} bytes", got.len());
    }
    // Now the size is known.
    let resp = player_open(&url, "GET", Some("bytes=10-19")).await;
    assert_eq!(
        resp.headers()["content-range"],
        format!("bytes 10-19/{}", site.data.len()).as_str()
    );
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_or_a_failure_cuts_the_player_off() {
    let td = Td::start().await;
    for pause in [true, false] {
        let site = piece_site(2).await;
        let id = submit_video(&td, &site).await;
        let url = play_after(&td, &id, 2).await;
        let mut body = player_open(&url, "GET", None).await.into_body();
        read_some(&mut body, 2 * PIECE).await;
        if pause {
            let (s, v) = td.call("POST", &format!("/jobs/{id}/pause"), None).await;
            assert!(s.is_success(), "{v}");
        } else {
            site.gone.store(2, std::sync::atomic::Ordering::SeqCst);
            site.open.send(PIECES).expect("open");
        }
        // Not a clean end: that would say this is the whole video.
        assert_eq!(read_rest(body).await, None, "pause: {pause}");
        let (s, v) = td
            .call("POST", &format!("/jobs/{id}/play"), Some(json!({})))
            .await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
    }
    // Before the first piece there is nothing to play.
    let site = piece_site(0).await;
    let id = submit_video(&td, &site).await;
    td.wait_state(&id, "transferring").await;
    let (s, v) = td
        .call("POST", &format!("/jobs/{id}/play"), Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert!(v.to_string().contains("first piece"), "{v}");
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_video_in_pieces_is_looked_at_without_downloading_it() {
    use axum::routing::get;
    let master = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080\nbig.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360\nsmall.m3u8\n";
    let media = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\na.ts\n#EXT-X-ENDLIST\n";
    let site = axum::Router::new()
        .route("/v/film.m3u8", get(move || async move { master }))
        .route("/v/big.m3u8", get(move || async move { media }))
        .route("/v/small.m3u8", get(move || async move { media }));
    let fx = Fixture::start_with_routes(vec![vec![0]], Behavior::default(), site).await;
    let url = fx.url("/v/film.m3u8");
    let td = Td::start().await;
    let ask = json!({"url": url, "headers": [["Referer", fx.url("/page")]], "cookies": ["a=1"]});

    let (s, v) = td.call("POST", "/videos/inspect", Some(ask.clone())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["qualities"][0]["height"], 1080, "{v}");
    assert_eq!(v["qualities"][1]["height"], 360, "{v}");
    assert_eq!((&v["seconds"], &v["problem"]), (&json!(6), &Value::Null));
    assert_eq!(td.call("GET", "/jobs", None).await.1["jobs"], json!([]));
    let (s, _) = td
        .call_as(None, "POST", "/videos/inspect", Some(ask.clone()))
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // An agent may, unless it is limited to certain sites, as for the download.
    let (_, free) = td.agent(json!({})).await;
    let (s, v) = td
        .call_as(Some(&free), "POST", "/videos/inspect", Some(ask.clone()))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, held) = td.agent(json!({"hosts": ["127.0.0.1"]})).await;
    let (s, v) = td
        .call_as(Some(&held), "POST", "/videos/inspect", Some(ask))
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");

    // A closed site, by the address or by the page it was on, is not even asked.
    for body in [
        json!({"url": "https://manifest.googlevideo.com/a.m3u8"}),
        json!({"url": url, "headers": [["referer", "https://youtube.com/w"]]}),
    ] {
        let (s, v) = td.call("POST", "/videos/inspect", Some(body)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        assert!(v.to_string().contains("does not allow"), "{v}");
    }
    let closed = Source::hls("https://youtube.com/a.m3u8", None).expect("source");
    let (s, v) = td
        .submit_raw(&JobRequest::to_dir(closed, td.out()), false)
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    td.stop().await;
}

/// Deleting a YouTube download that runs ends its programs and leaves nothing behind.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_youtube_download_is_not_played_and_goes_without_a_trace() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().expect("dir");
    let program = dir.path().join("yt-dlp");
    let script = r#"#!/bin/sh
case "$*" in *--dump-single-json*)
echo '{"title":"zoo","formats":[{"format_id":"18","ext":"mp4","protocol":"https","vcodec":"a","acodec":"a"}]}'; exit 0;; esac
printf 1234 >video.f18.mp4.part
exec sleep 300
"#;
    std::fs::write(&program, script).expect("script");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("mode");
    let mut cfg = test_config();
    cfg.youtube = Some(ndm_engine::YouTubeConfig {
        program: Some(program),
        keep_in: None,
    });
    let td = Td::start_cfg(dir, cfg).await;
    let page = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
    let req = JobRequest::to_dir(Source::hls(page, None).expect("source"), td.out());
    let (s, v) = td.submit_raw(&req, false).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["job"]["id"].as_str().expect("id").to_owned();
    let entries = || std::fs::read_dir(td.out()).map_or(0, Iterator::count);
    for _ in 0..500 {
        let work = std::fs::read_dir(td.out()).into_iter().flatten().flatten();
        if work
            .into_iter()
            .any(|e| e.path().join("video.f18.mp4.part").exists())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(entries(), 1, "the work folder");
    let (s, v) = td
        .call("POST", &format!("/jobs/{id}/play"), Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert!(v.to_string().contains("once it has finished"), "{v}");
    let (s, v) = td.call("DELETE", &format!("/jobs/{id}"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(entries(), 0);
    td.stop().await;
}

/// YouTube is for the person at this computer, not for the extension or an agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_app_and_the_command_line_may_take_youtube_videos() {
    let page = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
    let mut cfg = test_config();
    cfg.youtube = Some(ndm_engine::YouTubeConfig {
        program: Some("/nowhere/yt-dlp".into()),
        keep_in: None,
    });
    let td = Td::start_cfg(tempfile::tempdir().expect("dir"), cfg).await;
    let req = JobRequest::to_dir(Source::hls(page, Some(720)).expect("source"), td.out());
    let body = json!({"request": req});
    let ask = json!({"url": page});
    let (_, agent) = td.agent(json!({})).await;
    let (s, v) = td
        .call(
            "POST",
            "/tokens",
            Some(json!({"name": "b", "scope": "browser"})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let browser = v["token"].as_str().expect("token").to_owned();
    for token in [&agent, &browser] {
        for (path, body) in [("/jobs", &body), ("/videos/inspect", &ask)] {
            let (s, v) = td
                .call_as(Some(token), "POST", path, Some(body.clone()))
                .await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{path}: {v}");
            assert!(v.to_string().contains("does not allow"), "{path}: {v}");
        }
    }
    let (s, v) = td.call("POST", "/videos/inspect", Some(ask)).await;
    assert!(v.to_string().contains("cannot start"), "{s} {v}");
    // Only the one form of the address, so that one video is one download.
    for other in ["https://youtu.be/jNQXAC9IVRw", "https://www.youtube.com/"] {
        let (s, v) = td
            .call("POST", "/videos/inspect", Some(json!({"url": other})))
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        assert!(v.to_string().contains("does not allow"), "{v}");
    }
    let (s, v) = td.call("POST", "/jobs", Some(body)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    td.stop().await;

    // An engine that was not told to: closed to everyone.
    let td = Td::start().await;
    let (s, v) = td.submit_raw(&req, false).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    td.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_may_help_can_be_changed_until_a_download_has_finished() {
    let slow = Behavior {
        chunk_delay: Duration::from_millis(15),
        ..Behavior::default()
    };
    let data = pattern(4 << 20, 86);
    let fx = Fixture::start(vec![data.clone()], slow).await;
    let td = Td::start().await;
    let on = json!({"together": {}});

    let unknown = format!("/jobs/{}/helpers", JobId::new());
    let (s, v) = td.call("PUT", &unknown, Some(on.clone())).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");

    let id = td.submit(&fx.url("/file"), 2).await;
    td.wait_job(&id, "running", |j| {
        j["progress"]["bytes_done"].as_u64() > Some(200_000)
    })
    .await;
    let (s, v) = td.call("POST", &format!("/jobs/{id}/pause"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");

    let at = format!("/jobs/{id}/helpers");
    let (s, j) = td.call("PUT", &at, Some(on.clone())).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["state"]["state"], "paused", "{j}");
    assert!(j["request"]["policy"]["together"].is_object(), "{j}");
    let (s, j) = td.call("PUT", &at, Some(json!({"together": null}))).await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert!(j["request"]["policy"]["together"].is_null(), "{j}");
    let (s, j) = td.call("PUT", &at, Some(on.clone())).await;
    assert_eq!(s, StatusCode::OK, "{j}");

    let (s, v) = td.call("POST", &format!("/jobs/{id}/resume"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let j = td.wait_state(&id, "done").await;
    let path = j["receipt"]["path"].as_str().expect("path");
    assert!(std::fs::read(path).expect("file") == data);
    let (s, v) = td.call("PUT", &at, Some(on)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    td.stop().await;
}
