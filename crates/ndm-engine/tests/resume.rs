//! Crash-resume: abort the engine mid-download, start a fresh engine from the
//! same store, and require a byte-exact result that did not re-download everything.
#![allow(missing_docs)]

mod common;

use std::time::Duration;

use common::{Behavior, Fixture, Harness, pattern, request, sha256_hex, test_config};
use ndm_engine::{Engine, EngineConfig, JobOutcome, Progress};
use ndm_types::JobState;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const SIZE: usize = 2 << 20;

async fn wait_for_checkpoint(h: &Harness, id: ndm_types::JobId) -> u64 {
    for _ in 0..500 {
        let done: u64 = h
            .store
            .load_segments(id)
            .expect("segments")
            .iter()
            .map(|s| s.done)
            .sum();
        if done > 128 * 1024 {
            return done;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no checkpoint appeared");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killed_download_resumes_from_checkpoint() {
    let data = pattern(SIZE, 21);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            chunk_delay: Duration::from_millis(4),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let req = request(&fx.url("/file"), &h.out(), 4);
    let job = h.engine.submit(&req, false).expect("submit");

    // First "process": run, wait for a checkpoint, then kill it without any cleanup.
    let (tx, _rx) = watch::channel(Progress::default());
    let engine = h.engine.clone();
    let id = job.id;
    let task = tokio::spawn(async move { engine.run_job(id, CancellationToken::new(), tx).await });
    let done_at_kill = wait_for_checkpoint(&h, id).await;
    task.abort();
    let _ = task.await;
    tokio::time::sleep(Duration::from_millis(100)).await; // let in-flight server writes drain

    let state = h.store.get_job(id).expect("job").state;
    assert!(
        state.is_in_flight(),
        "crashed job should look in-flight, got {state:?}"
    );
    assert!(
        h.store
            .resumable_jobs()
            .expect("resumable")
            .iter()
            .any(|j| j.id == id)
    );

    // Second "process": a brand-new engine over the same database.
    fx.set(|b| b.chunk_delay = Duration::ZERO);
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

    assert_eq!(
        sha256_hex(&std::fs::read(&r.path).expect("read")),
        sha256_hex(&data)
    );
    assert_eq!(r.sha256, sha256_hex(&data));
    assert!(std::fs::read(&r.path).expect("read") == data);

    // The resumed run wrote strictly less than the whole file: it skipped what was
    // checkpointed. (`bytes_downloaded` counts bytes this process wrote; the server's own
    // counter is useless here because a fast server over-sends into socket buffers.)
    assert!(done_at_kill > 0);
    assert!(
        r.bytes_downloaded + done_at_kill <= SIZE as u64 + 4 * 64 * 1024,
        "second run fetched {} bytes although {done_at_kill} were checkpointed: {:#?}",
        r.bytes_downloaded,
        h.store.events_for(id)
    );
    assert!(
        r.bytes_downloaded < SIZE as u64,
        "resume re-downloaded everything"
    );
    assert_eq!(h.store.get_job(id).expect("job").state, JobState::Done);
    assert!(h.store.get_receipt(id).expect("receipt").is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_via_cancel_then_resume() {
    let data = pattern(SIZE, 22);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            chunk_delay: Duration::from_millis(4),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let job = h
        .engine
        .submit(&request(&fx.url("/file"), &h.out(), 4), false)
        .expect("submit");

    let cancel = CancellationToken::new();
    let (tx, _rx) = watch::channel(Progress::default());
    let engine = h.engine.clone();
    let (id, c2) = (job.id, cancel.clone());
    let task = tokio::spawn(async move { engine.run_job(id, c2, tx).await });
    wait_for_checkpoint(&h, id).await;
    cancel.cancel();
    let outcome = task.await.expect("join").expect("engine");
    assert_eq!(outcome, JobOutcome::Paused);
    assert_eq!(h.store.get_job(id).expect("job").state, JobState::Paused);

    fx.set(|b| b.chunk_delay = Duration::ZERO);
    let JobOutcome::Done(r) = h.run(id).await else {
        panic!("expected Done")
    };
    assert!(std::fs::read(&r.path).expect("read") == data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changed_file_between_runs_is_not_spliced() {
    let v1 = pattern(SIZE, 23);
    let v2 = pattern(SIZE, 24);
    let fx = Fixture::start(
        vec![v1, v2.clone()],
        Behavior {
            chunk_delay: Duration::from_millis(4),
            swap_after_gets: Some(1000),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let job = h
        .engine
        .submit(&request(&fx.url("/file"), &h.out(), 4), false)
        .expect("submit");
    let (tx, _rx) = watch::channel(Progress::default());
    let engine = h.engine.clone();
    let id = job.id;
    let task = tokio::spawn(async move { engine.run_job(id, CancellationToken::new(), tx).await });
    wait_for_checkpoint(&h, id).await;
    task.abort();
    let _ = task.await;

    // The server now serves a different version under a new ETag.
    fx.set(|b| {
        b.swap_after_gets = Some(1);
        b.chunk_delay = Duration::ZERO;
    });
    let JobOutcome::Done(r) = h.run(id).await else {
        panic!("expected Done")
    };
    assert!(
        std::fs::read(&r.path).expect("read") == v2,
        "resumed file mixes versions"
    );
    assert!(r.restarts >= 1);
}

/// After a crash the hasher continues from its persisted checkpoint instead of
/// re-reading the finished prefix, and the digests are still those of the whole file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_hashes_only_the_tail() {
    let data = pattern(SIZE, 25);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            chunk_delay: Duration::from_millis(4),
            ..Behavior::default()
        },
    )
    .await;
    let cfg = ndm_engine::EngineConfig {
        hash_block: 64 * 1024,
        ..test_config()
    };
    let h = Harness::new(cfg.clone());
    // One connection, so the frontier equals the progress of the single segment.
    let job = h
        .engine
        .submit(&request(&fx.url("/file"), &h.out(), 1), false)
        .expect("submit");
    let (tx, _rx) = watch::channel(Progress::default());
    let engine = h.engine.clone();
    let id = job.id;
    let task = tokio::spawn(async move { engine.run_job(id, CancellationToken::new(), tx).await });

    // Wait until a hash checkpoint beyond 512 KiB has been persisted, then "crash".
    let mut offset = 0;
    for _ in 0..1000 {
        if let Some((o, _)) = h.store.load_hash_checkpoint(id).expect("load")
            && o >= 512 * 1024
        {
            offset = o;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(offset >= 512 * 1024, "no hash checkpoint was persisted");
    task.abort();
    let _ = task.await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The final persisted state is what a restart sees.
    let (offset, _) = h
        .store
        .load_hash_checkpoint(id)
        .expect("load")
        .expect("checkpoint");
    let frontier: u64 = h
        .store
        .load_segments(id)
        .expect("segments")
        .iter()
        .map(|s| s.done)
        .sum();
    assert!(
        offset <= frontier,
        "checkpoint {offset} beyond frontier {frontier}"
    );

    fx.set(|b| b.chunk_delay = Duration::ZERO);
    let engine2 = Engine::new(cfg, h.store.clone()).expect("engine");
    let (tx, rx) = watch::channel(Progress::default());
    let JobOutcome::Done(r) = engine2
        .run_job(id, CancellationToken::new(), tx)
        .await
        .expect("engine")
    else {
        panic!("expected Done")
    };
    assert_eq!(r.sha256, sha256_hex(&data));
    assert_eq!(r.blake3, blake3::hash(&data).to_hex().to_string());
    assert!(std::fs::read(&r.path).expect("read") == data);
    let read = rx.borrow().hash_read_bytes;
    assert_eq!(
        read,
        SIZE as u64 - offset,
        "hasher re-read the prefix (read {read}, checkpoint at {offset})"
    );
    assert_eq!(
        h.store.load_hash_checkpoint(id).expect("load"),
        None,
        "cleared on finish"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_last_byte_is_reported_before_the_file_is_saved() {
    let data = pattern(SIZE, 9);
    let fx = Fixture::start(vec![data], Behavior::default()).await;
    let h = Harness::new(EngineConfig {
        // No checkpoint on the way; the count must not wait for a tick either.
        checkpoint_interval: Duration::from_secs(60),
        debug_materialise_delay: Duration::from_secs(1),
        ..test_config()
    });
    let job = h
        .engine
        .submit(&request(&fx.url("/file"), &h.out(), 4), false)
        .expect("submit");
    let (tx, mut rx) = watch::channel(Progress::default());
    let saving = async {
        let p = rx
            .wait_for(|p| p.phase == "materialising")
            .await
            .expect("never said it was saving");
        (p.bytes_done, p.total)
    };
    let (outcome, seen) = tokio::join!(
        h.engine.run_job(job.id, CancellationToken::new(), tx),
        saving
    );
    assert!(matches!(outcome.expect("engine"), JobOutcome::Done(_)));
    assert_eq!(seen, (SIZE as u64, Some(SIZE as u64)));
}
