//! Slow-loris / stalled connections: a connection that goes quiet must time
//! out (per-read timeout) and its segment be retried, not hang the job.
#![allow(missing_docs)]

mod common;

use std::time::{Duration, Instant};

use common::{Behavior, Fixture, Harness, pattern, request, sha256_hex, test_config};
use ndm_engine::{EngineConfig, JobOutcome};

fn quick_timeout() -> EngineConfig {
    EngineConfig {
        read_timeout: Duration::from_millis(300),
        ..test_config()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_body_times_out_and_the_segment_is_retried() {
    let data = pattern(1 << 20, 41);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            stall_bodies: 2,
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(quick_timeout());
    let started = Instant::now();
    let JobOutcome::Done(r) = h.download(&request(&fx.url("/file"), &h.out(), 4)).await else {
        panic!("expected Done")
    };
    assert_eq!(r.sha256, sha256_hex(&data));
    assert!(std::fs::read(&r.path).expect("read") == data);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "took {:?}",
        started.elapsed()
    );
    // 1 probe + 4 segments + at least the 2 retries of the stalled ones.
    assert!(
        fx.get_requests().len() >= 7,
        "{:?}",
        fx.get_requests().len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_that_never_answers_times_out_and_is_retried() {
    let data = pattern(512 * 1024, 42);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            // The resolve probe is GET #1 and also stalls once.
            stall_headers: 3,
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(quick_timeout());
    let started = Instant::now();
    let JobOutcome::Done(r) = h.download(&request(&fx.url("/file"), &h.out(), 2)).await else {
        panic!("expected Done")
    };
    assert!(std::fs::read(&r.path).expect("read") == data);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_but_steady_stream_is_not_cut_off() {
    // Progress resets the read timeout: only *silence* is punished.
    let data = pattern(128 * 1024, 43);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            chunk: 8 * 1024,
            chunk_delay: Duration::from_millis(100),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(quick_timeout());
    let mut req = request(&fx.url("/file"), &h.out(), 1);
    req.policy.hash = None; // checksums mean many small parts
    let JobOutcome::Done(r) = h.download(&req).await else {
        panic!("expected Done")
    };
    assert!(std::fs::read(&r.path).expect("read") == data);
    assert_eq!(
        fx.get_requests().len(),
        2,
        "probe + one segment, no retries"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_connection_is_replaced_long_before_the_read_timeout() {
    let data = pattern(1 << 20, 44);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            stall_bodies: 2,
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(EngineConfig {
        read_timeout: Duration::from_secs(30),
        stall_timeout: Duration::from_millis(200),
        ..test_config()
    });
    let started = Instant::now();
    let JobOutcome::Done(r) = h.download(&request(&fx.url("/file"), &h.out(), 4)).await else {
        panic!("expected Done")
    };
    assert_eq!(r.sha256, sha256_hex(&data));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_speed_cap_does_not_look_like_a_stall() {
    // Parts of 100 KiB: too small to split, so any fifth part request is a false stall.
    let data = pattern(400 * 1024, 45);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::new(EngineConfig {
        stall_timeout: Duration::from_millis(100),
        ..test_config()
    });
    let mut req = request(&fx.url("/file"), &h.out(), 4);
    req.policy.max_bytes_per_sec = Some(100 * 1024);
    req.policy.hash = None; // checksums mean many small parts
    let JobOutcome::Done(r) = h.download(&req).await else {
        panic!("expected Done")
    };
    assert!(std::fs::read(&r.path).expect("read") == data);
    assert_eq!(fx.get_requests().len(), 5, "probe + four segments");
}
