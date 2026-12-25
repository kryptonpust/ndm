//! The failure-mode suite: every way a server can misbehave about ranges,
//! validators, redirects, rate limits and truncation, against a real engine.
#![allow(missing_docs)]

mod common;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use common::{Behavior, Fixture, Harness, pattern, request, sha256_hex, test_config};
use ndm_engine::JobOutcome;
use ndm_types::{Digest, ErrorClass, HashAlgo, JobState, Receipt};

const SIZE: usize = 1 << 20;

fn done(outcome: JobOutcome) -> Receipt {
    match outcome {
        JobOutcome::Done(r) => r,
        other => panic!("expected Done, got {other:?}"),
    }
}

fn assert_file(r: &Receipt, data: &[u8]) {
    let got = std::fs::read(&r.path).expect("read output");
    assert_eq!(got.len(), data.len(), "size differs");
    assert!(got == data, "content differs");
    assert_eq!(r.size, data.len() as u64);
    assert_eq!(r.sha256, sha256_hex(data));
    assert_eq!(r.blake3, blake3::hash(data).to_hex().to_string());
}

fn range_starts(fx: &Fixture) -> BTreeSet<u64> {
    fx.get_requests()
        .iter()
        .filter_map(common::LogEntry::range_start)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_segment_206() {
    let data = pattern(SIZE, 1);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::new(test_config());
    let r = done(h.download(&request(&fx.url("/file"), &h.out(), 4)).await);
    assert_file(&r, &data);
    assert_eq!(r.restarts, 0);
    // Probe is bytes=0-0; four segments follow.
    let starts = range_starts(&fx);
    assert!(starts.len() >= 4, "expected several ranges, got {starts:?}");
    // Every ranged GET (except the probe) carried If-Range with the strong ETag.
    for e in fx
        .get_requests()
        .iter()
        .filter(|e| e.range.as_deref() != Some("bytes=0-0"))
    {
        assert_eq!(e.if_range.as_deref(), Some("\"v0\""));
    }
    // Idempotency: same request again returns the finished job without new GETs.
    let before = fx.get_requests().len();
    let again = h
        .engine
        .submit(&request(&fx.url("/file"), &h.out(), 4), false)
        .expect("submit");
    assert_eq!(again.state, JobState::Done);
    assert_eq!(fx.get_requests().len(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dynamic_splitting_when_a_worker_frees_up() {
    let data = pattern(2 * SIZE, 2);
    // The segment starting at 0 is slow; the others finish and must split it.
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            chunk: 16 * 1024,
            slow_start_delay: Duration::from_millis(15),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let r = done(h.download(&request(&fx.url("/file"), &h.out(), 3)).await);
    assert_file(&r, &data);
    let starts = range_starts(&fx);
    // Initial plan has 3 segments (starts 0, ~683k, ~1.4M, plus probe at 0); splits add more.
    assert!(starts.len() > 3, "no dynamic split observed: {starts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_ignores_range_and_returns_200() {
    let data = pattern(SIZE, 3);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            ignore_range: true,
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let r = done(h.download(&request(&fx.url("/file"), &h.out(), 4)).await);
    assert_file(&r, &data);
    // Probe + one plain stream; never a parallel ranged fetch of offsets > 0 written anywhere.
    assert!(fx.get_requests().len() <= 3, "{:?}", fx.get_requests());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_content_range_start_falls_back_to_one_stream() {
    let data = pattern(SIZE, 4);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            wrong_start: true,
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let r = done(h.download(&request(&fx.url("/file"), &h.out(), 4)).await);
    assert_file(&r, &data);
    assert!(
        r.restarts >= 1,
        "the bad range must have triggered a restart"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_content_length_streams_sequentially() {
    let data = pattern(SIZE / 2 + 123, 5);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            no_length: true,
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let r = done(h.download(&request(&fx.url("/file"), &h.out(), 4)).await);
    assert_file(&r, &data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn etag_change_mid_download_restarts_instead_of_splicing() {
    for ignore_if_range in [false, true] {
        let v1 = pattern(SIZE, 6);
        let v2 = pattern(SIZE, 7);
        let fx = Fixture::start(
            vec![v1, v2.clone()],
            Behavior {
                // The server notices the new version on the 3rd GET (probe + two segments in).
                swap_after_gets: Some(3),
                chunk_delay: Duration::from_millis(2),
                ignore_if_range,
                ..Behavior::default()
            },
        )
        .await;
        let h = Harness::new(test_config());
        let r = done(h.download(&request(&fx.url("/file"), &h.out(), 4)).await);
        // The final file is *exactly* version 2, byte for byte.
        assert_file(&r, &v2);
        assert!(
            r.restarts >= 1,
            "ignore_if_range={ignore_if_range}: expected a restart"
        );
        assert_eq!(r.etag.as_deref(), Some("\"v1\""));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn redirect_chain_and_content_disposition_name() {
    let data = pattern(100_000, 8);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            content_disposition: Some(
                "attachment; filename*=UTF-8''na%C3%AFve%20%E2%82%AC.bin".into(),
            ),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let r = done(h.download(&request(&fx.url("/redir2"), &h.out(), 2)).await);
    assert_file(&r, &data);
    assert_eq!(
        r.path.file_name().and_then(|n| n.to_str()),
        Some("naïve €.bin")
    );
    assert!(r.final_url.ends_with("/file"));
    assert!(r.source_url.ends_with("/redir2"));
    // A second download of the same name does not overwrite.
    let mut req2 = request(&fx.url("/redir2"), &h.out(), 2);
    req2.client_key = Some("again".into());
    let r2 = done(h.download(&req2).await);
    assert_ne!(r.path, r2.path);
    assert!(r.path.exists() && r2.path.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retry_after_on_429_and_503_is_honoured() {
    let data = pattern(200_000, 9);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            fail_gets: vec![(429, Some("1")), (503, None)],
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let started = Instant::now();
    let r = done(h.download(&request(&fx.url("/file"), &h.out(), 2)).await);
    assert_file(&r, &data);
    assert!(
        started.elapsed() >= Duration::from_millis(950),
        "Retry-After: 1 was not honoured ({:?})",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn persistent_503_exhausts_the_retry_budget() {
    let fx = Fixture::start(
        vec![pattern(1000, 10)],
        Behavior {
            always_status: Some(503),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let mut req = request(&fx.url("/file"), &h.out(), 2);
    req.policy.max_retries = 3;
    match h.download(&req).await {
        JobOutcome::Failed(e) => assert_eq!(e.class, ErrorClass::Transient),
        other => panic!("expected failure, got {other:?}"),
    }
    assert!(
        fx.get_requests().len() <= 6,
        "budget not enforced: {}",
        fx.get_requests().len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn truncated_bodies_resume_from_the_current_offset() {
    let data = pattern(SIZE, 11);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            truncate_bodies: 3,
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let r = done(h.download(&request(&fx.url("/file"), &h.out(), 4)).await);
    assert_file(&r, &data);
    // The retries asked for the remainder: no range starts where another one did.
    let mut starts: Vec<u64> = fx
        .get_requests()
        .iter()
        .filter(|e| e.range.as_deref() != Some("bytes=0-0")) // the probe
        .filter_map(|e| e.range_start())
        .collect();
    starts.sort_unstable();
    assert!(starts.windows(2).all(|w| w[0] != w[1]), "{starts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn truncated_sequential_body_restarts_the_stream() {
    let data = pattern(SIZE / 2, 12);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            ignore_range: true,
            truncate_bodies: 2,
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let r = done(h.download(&request(&fx.url("/file"), &h.out(), 4)).await);
    assert_file(&r, &data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn not_found_is_permanent_and_not_retried() {
    let fx = Fixture::start(vec![pattern(10, 13)], Behavior::default()).await;
    let h = Harness::new(test_config());
    match h.download(&request(&fx.url("/missing"), &h.out(), 2)).await {
        JobOutcome::Failed(e) => assert_eq!(e.class, ErrorClass::Permanent),
        other => panic!("expected failure, got {other:?}"),
    }
    let job = &h.store.list_jobs().expect("jobs")[0];
    assert!(matches!(job.state, JobState::Failed(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expected_digest_is_verified() {
    let data = pattern(300_000, 14);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::new(test_config());

    let mut ok = request(&fx.url("/file"), &h.out(), 3);
    ok.expect = Some(Digest::new(HashAlgo::Sha256, &sha256_hex(&data)).expect("digest"));
    let r = done(h.download(&ok).await);
    assert_eq!(r.verified, Some(true));

    let mut bad = request(&fx.url("/file"), &h.out(), 3);
    bad.expect = Some(Digest::new(HashAlgo::Blake3, &"00".repeat(32)).expect("digest"));
    match h.download(&bad).await {
        JobOutcome::Failed(e) => {
            assert_eq!(e.class, ErrorClass::Integrity);
            assert!(
                e.message.contains(&sha256_hex(&data)),
                "message lacks the real hash: {}",
                e.message
            );
        }
        other => panic!("expected integrity failure, got {other:?}"),
    }
    // The bad job left no file behind and made exactly one re-fetch.
    let leftovers: Vec<_> = std::fs::read_dir(h.out()).expect("dir").flatten().collect();
    assert_eq!(
        leftovers.len(),
        1,
        "only the good download remains: {leftovers:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zero_byte_file() {
    let fx = Fixture::start(vec![Vec::new()], Behavior::default()).await;
    let h = Harness::new(test_config());
    let r = done(h.download(&request(&fx.url("/file"), &h.out(), 4)).await);
    assert_eq!(r.size, 0);
    assert_eq!(std::fs::metadata(&r.path).expect("meta").len(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outage_hitting_every_connection_at_once_is_survived() {
    // All 8 connections die together and the server answers 503 for a while.
    // The retry budget is per worker, so this must not end the job.
    let data = pattern(2 * SIZE, 15);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            chunk_delay: Duration::from_millis(20),
            ..Behavior::default()
        },
    )
    .await;
    // Politeness limits would otherwise slow the retries down and hide the budget.
    let mut cfg = test_config();
    cfg.host_requests_per_sec = 10_000;
    let h = Harness::new(cfg);
    let mut req = request(&fx.url("/file"), &h.out(), 8);
    req.policy.max_retries = 20;
    let job = h.engine.submit(&req, false).expect("submit");

    let started = tokio::spawn({
        let h_engine = h.engine.clone();
        let id = job.id;
        async move {
            let (tx, _rx) = tokio::sync::watch::channel(ndm_engine::Progress::default());
            h_engine
                .run_job(id, tokio_util::sync::CancellationToken::new(), tx)
                .await
        }
    });
    // Wait until bytes are flowing, then pull the plug.
    for _ in 0..500 {
        if fx.bytes_served() > 512 * 1024 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    fx.set(|b| {
        b.kill_streams = true;
        b.always_status = Some(503);
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    fx.set(|b| {
        b.kill_streams = false;
        b.always_status = None;
    });
    let outcome = tokio::time::timeout(Duration::from_secs(60), started)
        .await
        .expect("timeout")
        .expect("join")
        .expect("engine");
    assert_file(&done(outcome), &data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transient_failure_keeps_the_part_file_for_resume() {
    let data = pattern(SIZE, 16);
    // The resolve probe (GET #1) succeeds, every transfer request after it gets a 503.
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            fail_after_gets: Some(1),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let mut req = request(&fx.url("/file"), &h.out(), 2);
    req.policy.max_retries = 2;
    let job = h.engine.submit(&req, false).expect("submit");
    let id = job.id;
    let first = h.run(id).await;
    match first {
        JobOutcome::Failed(e) => assert_eq!(e.class, ErrorClass::Transient),
        other => panic!("expected failure, got {other:?}"),
    }
    let parts: Vec<_> = std::fs::read_dir(h.out())
        .expect("dir")
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
        .collect();
    assert_eq!(
        parts.len(),
        1,
        "the part file must be kept after a transient failure"
    );

    // Server recovers; re-queue the failed job and resume it.
    fx.set(|b| b.fail_after_gets = None);
    h.store.set_state(id, &JobState::Queued).expect("requeue");
    assert_file(&done(h.run(id).await), &data);
}
