//! Secret job headers go to the origin of the job's own URL and nowhere else,
//! whoever that origin redirects to; the other headers go everywhere.
#![allow(missing_docs)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::any;
use common::{Behavior, Fixture, Harness, LogEntry, pattern, request, test_config};
use ndm_engine::{Engine, JobOutcome, Progress};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const SIZE: usize = 2 << 20;
const REFERER: &str = "http://page.example/downloads";
/// What another origin learns of it.
const REFERER_ORIGIN: &str = "http://page.example/";
const SECRETS: [(&str, &str); 5] = [
    ("Authorization", "Bearer s3cr3t"),
    ("X-Api-Key", "s3cr3t-key"),
    ("Cookie", "sid=s3cr3t"),
    ("Proxy-Authorization", "Basic s3cr3t"),
    ("PRIVATE-TOKEN", "s3cr3t-token"),
];

type Seen = Arc<Mutex<Vec<HeaderMap>>>;

/// A route that records the request headers and redirects to `to`.
fn redirect_route(path: &str, to: String, seen: &Seen) -> Router {
    let seen = Arc::clone(seen);
    Router::new().route(
        path,
        any(move |headers: HeaderMap| {
            seen.lock().expect("seen").push(headers);
            let to = to.clone();
            async move { (StatusCode::FOUND, [(header::LOCATION, to)]) }
        }),
    )
}

fn slow() -> Behavior {
    Behavior {
        chunk_delay: Duration::from_millis(4),
        ..Behavior::default()
    }
}

fn is_part(e: &LogEntry) -> bool {
    e.method == "GET" && e.range.as_deref().is_some_and(|r| r != "bytes=0-0")
}

/// Download `url` with the secret headers: pause once some of it is checkpointed,
/// then finish with a fresh engine (a new process). Returns how many requests
/// `target` had logged at the pause.
async fn download_with_pause(url: &str, target: &Fixture, data: &[u8]) -> usize {
    let h = Harness::new(test_config());
    let mut req = request(url, &h.out(), 4);
    req.headers = SECRETS
        .iter()
        .chain(&[("Referer", REFERER)])
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let id = h.engine.submit(&req, false).expect("submit").id;

    let cancel = CancellationToken::new();
    let (tx, _rx) = watch::channel(Progress::default());
    let (engine, c2) = (h.engine.clone(), cancel.clone());
    let task = tokio::spawn(async move { engine.run_job(id, c2, tx).await });
    let mut done = 0;
    for _ in 0..500 {
        let segments = h.store.load_segments(id).expect("segments");
        done = segments.iter().map(|s| s.done).sum();
        if done > 128 * 1024 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(done > 128 * 1024, "no checkpoint appeared");
    cancel.cancel();
    let outcome = task.await.expect("join").expect("engine");
    assert_eq!(outcome, JobOutcome::Paused);
    let at_pause = target.log().len();

    target.set(|b| b.chunk_delay = Duration::ZERO);
    let engine2 = Engine::new(test_config(), h.store.clone()).expect("engine");
    let (tx, _rx) = watch::channel(Progress::default());
    let outcome = tokio::time::timeout(
        Duration::from_secs(60),
        engine2.run_job(id, CancellationToken::new(), tx),
    )
    .await
    .expect("timeout")
    .expect("engine");
    let JobOutcome::Done(r) = outcome else {
        panic!("expected Done, got {outcome:?}")
    };
    assert!(std::fs::read(&r.path).expect("read") == data);
    at_pause
}

/// The log covers every kind of request: HEAD, probe, parts before and after the pause.
fn assert_all_kinds(log: &[LogEntry], at_pause: usize) {
    assert!(log.iter().any(|e| e.method == "HEAD"));
    assert!(log.iter().any(|e| e.range.as_deref() == Some("bytes=0-0")));
    assert!(log[..at_pause].iter().any(is_part));
    assert!(log[at_pause..].iter().any(is_part));
}

fn assert_has_secrets(h: &HeaderMap) {
    for (name, value) in SECRETS {
        assert_eq!(h.get(name).expect(name), value);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secret_headers_never_reach_another_origin() {
    let data = pattern(SIZE, 81);
    let b = Fixture::start(vec![data.clone()], slow()).await;
    let seen = Seen::default();
    let route = redirect_route("/go", b.url("/file"), &seen);
    let a = Fixture::start_with_routes(vec![vec![0]], Behavior::default(), route).await;

    let at_pause = download_with_pause(&a.url("/go"), &b, &data).await;

    let seen = seen.lock().expect("seen");
    assert!(!seen.is_empty());
    seen.iter().for_each(assert_has_secrets);

    let log = b.log();
    assert_all_kinds(&log, at_pause);
    let leaks: Vec<_> = log
        .iter()
        .flat_map(|e| {
            SECRETS
                .iter()
                .filter(|(name, _)| e.headers.contains_key(*name))
                .map(move |(name, _)| format!("{} {:?}: {name}", e.method, e.range))
        })
        .collect();
    assert!(leaks.is_empty(), "leaked to the other origin: {leaks:#?}");
    for e in &log {
        assert_eq!(e.headers.get("referer").expect("referer"), REFERER_ORIGIN);
        assert_eq!(e.headers.get("accept-encoding").expect("ae"), "identity");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secret_headers_survive_a_redirect_within_the_origin() {
    let data = pattern(SIZE, 82);
    let a = Fixture::start(vec![data.clone()], slow()).await;
    let at_pause = download_with_pause(&a.url("/redir2"), &a, &data).await;
    let log = a.log();
    assert_all_kinds(&log, at_pause);
    log.iter().for_each(|e| assert_has_secrets(&e.headers));
}

/// `user:password@` in the job's URL is an `Authorization` header with the same rule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn url_credentials_stay_on_the_job_origin() {
    let data = pattern(200_000, 83);
    let b = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let seen = Seen::default();
    let route = redirect_route("/go", b.url("/file"), &seen);
    let a = Fixture::start_with_routes(vec![data], Behavior::default(), route).await;
    let h = Harness::new(test_config());
    let with_login = |path: &str| a.url(path).replace("http://", "http://us%40er:pw@");

    for (n, path) in [(1, "/go"), (2, "/redir1")] {
        let req = request(&with_login(path), &h.out_n(n), 2);
        assert!(matches!(h.download(&req).await, JobOutcome::Done(_)));
    }

    let basic = "Basic dXNAZXI6cHc="; // us@er:pw
    let seen = seen.lock().expect("seen");
    assert!(!seen.is_empty() && seen.iter().all(|s| s["authorization"] == basic));
    assert!(!a.log().is_empty() && a.log().iter().all(|e| e.headers["authorization"] == basic));
    assert!(!b.log().is_empty());
    assert!(
        b.log()
            .iter()
            .all(|e| !e.headers.contains_key("authorization"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_redirect_loop_fails_the_job() {
    let seen = Seen::default();
    let route = redirect_route("/loop", "/loop".into(), &seen);
    let a = Fixture::start_with_routes(vec![vec![0]], Behavior::default(), route).await;
    let h = Harness::new(test_config());
    let outcome = h.download(&request(&a.url("/loop"), &h.out(), 1)).await;
    let JobOutcome::Failed(e) = outcome else {
        panic!("expected Failed, got {outcome:?}")
    };
    assert!(e.message.contains("too many redirects"), "{e:?}");
    // HEAD and probe: the first request and ten redirects each, and no retries.
    assert_eq!(seen.lock().expect("seen").len(), 22);
}
