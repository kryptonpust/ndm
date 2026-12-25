//! Signed links behind a redirect expire while a large file is on its way: the engine
//! asks the job's own address for a new one and carries on where it was.
#![allow(missing_docs, clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use common::{Harness, pattern, request, sha256_hex, test_config};
use ndm_engine::JobOutcome;
use ndm_types::{ErrorClass, JobState};

struct Site {
    data: Vec<u8>,
    /// Requests one signature is good for.
    uses: usize,
    issued: AtomicUsize,
    used: AtomicUsize,
    served: AtomicUsize,
    /// The file changes when a second signature is issued.
    changes: bool,
}

async fn start(State(s): State<Arc<Site>>) -> Redirect {
    // HEAD and GET of one resolve each get a signature; all earlier ones stop working.
    let n = s.issued.fetch_add(1, Ordering::SeqCst) + 1;
    s.used.store(0, Ordering::SeqCst);
    Redirect::temporary(&format!("/signed?sig={n}"))
}

async fn signed(
    State(s): State<Arc<Site>>,
    Query(q): Query<std::collections::HashMap<String, usize>>,
    h: HeaderMap,
) -> Response {
    let issued = s.issued.load(Ordering::SeqCst);
    if q["sig"] != issued || s.used.fetch_add(1, Ordering::SeqCst) >= s.uses {
        // Not at once: what the signature was still good for arrives first.
        tokio::time::sleep(Duration::from_millis(150)).await;
        return StatusCode::FORBIDDEN.into_response();
    }
    let etag = if s.changes {
        format!("\"{issued}\"")
    } else {
        "\"same\"".into()
    };
    let len = s.data.len();
    let range = h
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok()?.strip_prefix("bytes=")?.split_once('-'))
        .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
    let Some((a, b)) = range else {
        return ([(header::ETAG, etag)], s.data.clone()).into_response();
    };
    s.served.fetch_add(b + 1 - a, Ordering::SeqCst);
    (
        StatusCode::PARTIAL_CONTENT,
        [
            (header::ETAG, etag),
            (header::CONTENT_RANGE, format!("bytes {a}-{b}/{len}")),
        ],
        s.data[a..=b].to_vec(),
    )
        .into_response()
}

async fn site(uses: usize, changes: bool) -> (Arc<Site>, String) {
    let s = Arc::new(Site {
        data: pattern(1 << 20, 7),
        uses,
        issued: AtomicUsize::new(0),
        used: AtomicUsize::new(0),
        served: AtomicUsize::new(0),
        changes,
    });
    let app = Router::new()
        .route("/start", get(start))
        .route("/signed", get(signed))
        .with_state(Arc::clone(&s));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/start", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await });
    (s, url)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_link_is_renewed_and_progress_kept() {
    // The probe uses one request, so three of the eight parts work per signature.
    let (s, url) = site(4, false).await;
    let h = Harness::new(test_config());
    let JobOutcome::Done(r) = h.download(&request(&url, &h.out(), 8)).await else {
        panic!("expected Done")
    };
    assert_eq!(r.sha256, sha256_hex(&s.data));
    assert_eq!(r.restarts, 0);
    let served = s.served.load(Ordering::SeqCst);
    assert!(served < s.data.len() * 2, "progress was kept: {served}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_that_never_works_fails_instead_of_looping() {
    let (s, url) = site(1, false).await;
    let h = Harness::new(test_config());
    let job = h
        .engine
        .submit(&request(&url, &h.out(), 4), false)
        .expect("submit");
    let out = tokio::time::timeout(Duration::from_secs(10), h.run(job.id)).await;
    assert!(matches!(out, Ok(JobOutcome::Failed(_))), "{out:?}");
    let JobState::Failed(e) = h.store.get_job(job.id).expect("job").state else {
        panic!("not failed")
    };
    assert_eq!(e.class, ErrorClass::NeedsInput);
    assert!(s.issued.load(Ordering::SeqCst) <= 4, "one renewal at most");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_that_changed_is_never_continued() {
    let (_s, url) = site(3, true).await;
    let h = Harness::new(test_config());
    let out = h.download(&request(&url, &h.out(), 8)).await;
    assert!(matches!(out, JobOutcome::Failed(_)), "{out:?}");
}
