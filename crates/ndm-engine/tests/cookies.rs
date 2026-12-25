//! Per-job cookies: sent to the right host only, isolated between jobs, and
//! never present in debug output, events or receipts.
#![allow(missing_docs)]

mod common;

use common::{Behavior, Fixture, Harness, pattern, request, test_config};
use ndm_engine::JobOutcome;
use ndm_types::Cookies;

const SECRET: &str = "s3cr3t-session-value-42";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cookies_are_per_job_and_never_logged() {
    let data = pattern(200_000, 71);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::new(test_config());

    let mut with = request(&fx.url("/file?with"), &h.out_n(1), 2);
    with.cookies = Cookies::from_header(&format!("sid={SECRET}; theme=dark"));
    let without = request(&fx.url("/file?without"), &h.out_n(2), 2);

    // Redacted wherever a request can be printed.
    let shown = format!("{with:?}");
    assert!(
        !shown.contains(SECRET) && !shown.contains("sid="),
        "{shown}"
    );

    // Two jobs run at the same time over the same engine: no cookie leaks across.
    let (a, b) = tokio::join!(h.download(&with), h.download(&without));
    let (JobOutcome::Done(ra), JobOutcome::Done(rb)) = (a, b) else {
        panic!("both jobs must finish")
    };
    assert!(std::fs::read(&ra.path).expect("read") == data);
    assert!(std::fs::read(&rb.path).expect("read") == data);

    let log = fx.log();
    let sent: Vec<_> = log.iter().filter(|e| e.cookie.is_some()).collect();
    assert!(!sent.is_empty(), "the cookie was never sent");
    for e in log.iter().filter(|e| e.path.ends_with("?with")) {
        let c = e.cookie.as_deref().unwrap_or_default();
        assert!(
            c.contains(&format!("sid={SECRET}")) && c.contains("theme=dark"),
            "cookie missing on {e:?}"
        );
    }
    for e in log.iter().filter(|e| e.path.ends_with("?without")) {
        assert_eq!(e.cookie, None, "cookie leaked into another job: {e:?}");
    }
    assert!(log.iter().any(|e| e.path.ends_with("?without")));
    // Every request of the job without cookies is clean; at least the segments carried the cookie.
    assert!(
        log.iter()
            .filter(|e| e.range.is_some())
            .any(|e| e.cookie.is_some())
    );

    // Not in the audit log, the receipts, or the job record's Debug output.
    for job in h.store.list_jobs().expect("jobs") {
        assert!(!format!("{job:?}").contains(SECRET));
        for ev in h.store.events_for(job.id).expect("events") {
            assert!(!ev.detail.contains(SECRET) && !ev.kind.contains(SECRET));
        }
        if let Some(r) = h.store.get_receipt(job.id).expect("receipt") {
            assert!(!serde_json::to_string(&r).expect("json").contains(SECRET));
        }
    }
}

/// Cookies are stored with the request, so a job resumed by a fresh engine
/// (a new process) still sends them; the database file is private to the user.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cookies_survive_a_restart_and_the_database_is_private() {
    let data = pattern(100_000, 72);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::new(test_config());
    let mut req = request(&fx.url("/file"), &h.out(), 1);
    req.cookies.push(format!("sid={SECRET}"));
    let job = h.engine.submit(&req, false).expect("submit");
    assert_eq!(
        h.store.get_job(job.id).expect("job").request.cookies.len(),
        1
    );

    let engine2 = ndm_engine::Engine::new(test_config(), h.store.clone()).expect("engine");
    let (tx, _rx) = tokio::sync::watch::channel(ndm_engine::Progress::default());
    let JobOutcome::Done(_) = engine2
        .run_job(job.id, tokio_util::sync::CancellationToken::new(), tx)
        .await
        .expect("run")
    else {
        panic!("expected Done")
    };
    let log = fx.log();
    assert!(!log.is_empty());
    assert!(
        log.iter()
            .all(|e| e.cookie.as_deref() == Some(&format!("sid={SECRET}")))
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(h.dir.path().join("ndm.db"))
            .expect("db")
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "database readable by others: {mode:o}");
    }
}
