//! Multi-job scheduling: concurrent-job limit, global connection cap,
//! priorities, pause of the whole queue, and the one-process-per-store lock.
#![allow(missing_docs)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Behavior, Fixture, Harness, pattern, request, sha256_hex, test_config};
use ndm_engine::{Engine, EngineConfig, JobOutcome, QueueObserver};
use ndm_store::Store;
use ndm_types::{JobId, JobState};
use tokio_util::sync::CancellationToken;

fn slow() -> Behavior {
    Behavior {
        chunk_delay: Duration::from_millis(3),
        ..Behavior::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_respects_job_and_connection_limits_and_priority() {
    let data = pattern(1 << 20, 31);
    let fx = Fixture::start(vec![data.clone()], slow()).await;
    let h = Harness::new(EngineConfig {
        max_concurrent_jobs: 2,
        max_global_connections: 3,
        ..test_config()
    });
    let mut ids = Vec::new();
    for (n, prio) in [0, 5, 1, 9, 3].into_iter().enumerate() {
        let mut req = request(&fx.url(&format!("/file?n={n}")), &h.out_n(n as u32), 4);
        req.policy.priority = prio;
        ids.push((h.engine.submit(&req, false).expect("submit").id, prio));
    }

    let started: Arc<Mutex<Vec<JobId>>> = Arc::default();
    let observer: QueueObserver = {
        let started = Arc::clone(&started);
        Arc::new(move |id, _rx| started.lock().expect("lock").push(id))
    };
    let results = tokio::time::timeout(
        Duration::from_secs(60),
        h.engine.run_queue(CancellationToken::new(), Some(observer)),
    )
    .await
    .expect("queue timed out")
    .expect("queue");

    assert_eq!(results.len(), 5);
    for (id, outcome) in &results {
        let Ok(JobOutcome::Done(r)) = outcome else {
            panic!("job {id} did not finish: {outcome:?}")
        };
        assert_eq!(r.sha256, sha256_hex(&data));
    }
    let stats = h.engine.stats();
    assert_eq!(stats.peak_running_jobs, 2, "job limit");
    assert!(
        (2..=3).contains(&stats.peak_connections),
        "global connection cap exceeded or unused: {stats:?}"
    );

    // Started in priority order: 9, 5, 3, 1, 0.
    let mut by_prio = ids.clone();
    by_prio.sort_by_key(|(_, p)| std::cmp::Reverse(*p));
    let want: Vec<JobId> = by_prio.into_iter().map(|(id, _)| id).collect();
    assert_eq!(*started.lock().expect("lock"), want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_the_queue_pauses_running_jobs_and_keeps_the_rest_queued() {
    let fx = Fixture::start(
        vec![pattern(2 << 20, 32)],
        Behavior {
            chunk_delay: Duration::from_millis(15),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(EngineConfig {
        max_concurrent_jobs: 1,
        ..test_config()
    });
    let ids: Vec<JobId> = (0..3)
        .map(|n| {
            h.engine
                .submit(
                    &request(&fx.url(&format!("/file?n={n}")), &h.out_n(n), 2),
                    false,
                )
                .expect("submit")
                .id
        })
        .collect();
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let engine = h.engine.clone();
    let q = tokio::spawn(async move { engine.run_queue(c2, None).await });
    tokio::time::sleep(Duration::from_millis(250)).await;
    cancel.cancel();
    let results = q.await.expect("join").expect("queue");

    assert_eq!(results.len(), 1, "only the first job had started");
    assert!(matches!(results[0].1, Ok(JobOutcome::Paused)));
    assert_eq!(
        h.store.get_job(ids[0]).expect("job").state,
        JobState::Paused
    );
    assert_eq!(
        h.store.get_job(ids[1]).expect("job").state,
        JobState::Queued
    );
    assert_eq!(
        h.store.get_job(ids[2]).expect("job").state,
        JobState::Queued
    );

    // A later queue run finishes everything.
    fx.set(|b| b.chunk_delay = Duration::ZERO);
    let results = h
        .engine
        .run_queue(CancellationToken::new(), None)
        .await
        .expect("queue");
    assert_eq!(results.len(), 3);
    assert!(
        results
            .iter()
            .all(|(_, r)| matches!(r, Ok(JobOutcome::Done(_))))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_engine_over_the_same_database_file_is_refused() {
    let h = Harness::new(test_config());
    let path = h.dir.path().join("ndm.db");
    // A second handle on the same file (as another process would have).
    let other = Store::open(&path).expect("open");
    let err = Engine::new(test_config(), other.clone())
        .err()
        .expect("must be locked");
    assert!(err.to_string().contains("another ndm process"), "{err}");
    // Read-only access still works.
    assert!(other.list_jobs().expect("list").is_empty());
    // Engines over clones of the *same* store are fine (same process).
    Engine::new(test_config(), h.store.clone()).expect("same store");
}
