//! Content-addressed cache: dedup, freshness check, cache-only jobs, move-and-index.
#![allow(missing_docs)]

mod common;

use common::{Behavior, Fixture, Harness, pattern, request, sha256_hex, test_config};
use ndm_engine::{CacheMode, JobOutcome};
use ndm_types::{Destination, Digest, HashAlgo, JobState};

const SIZE: usize = 600_000;

fn done(o: JobOutcome) -> ndm_types::Receipt {
    match o {
        JobOutcome::Done(r) => r,
        other => panic!("expected Done, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_request_is_served_from_cache_after_a_head_check() {
    let data = pattern(SIZE, 1);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::with_cache(test_config(), CacheMode::On);

    let r1 = done(h.download(&request(&fx.url("/file"), &h.out_n(1), 4)).await);
    assert!(!r1.from_cache);
    let gets = fx.get_requests().len();
    let served = fx.bytes_served();
    let heads = fx.head_requests();

    // Same source, different destination: a new RequestKey, so a new job.
    let r2 = done(h.download(&request(&fx.url("/file"), &h.out_n(2), 4)).await);
    assert!(r2.from_cache, "should come from the cache");
    assert_ne!(r1.job_id, r2.job_id);
    assert_eq!(std::fs::read(&r2.path).expect("read"), data);
    assert_eq!(r2.sha256, sha256_hex(&data));
    assert_eq!(r2.bytes_downloaded, 0);
    assert_eq!(fx.get_requests().len(), gets, "no GET for a cache hit");
    assert_eq!(fx.bytes_served(), served, "no body bytes for a cache hit");
    assert_eq!(fx.head_requests(), heads + 1, "exactly one freshness HEAD");

    // The destination is independent of the blob (no hard link).
    std::fs::write(&r2.path, b"edited").expect("edit");
    let r3 = done(h.download(&request(&fx.url("/file"), &h.out_n(3), 4)).await);
    assert!(r3.from_cache);
    assert_eq!(std::fs::read(&r3.path).expect("read"), data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changed_source_is_downloaded_again() {
    let v1 = pattern(SIZE, 2);
    let v2 = pattern(SIZE + 1000, 3);
    let fx = Fixture::start(vec![v1.clone(), v2.clone()], Behavior::default()).await;
    let h = Harness::with_cache(test_config(), CacheMode::On);
    done(h.download(&request(&fx.url("/file"), &h.out_n(1), 4)).await);
    fx.set_version(1);
    let gets = fx.get_requests().len();
    let r = done(h.download(&request(&fx.url("/file"), &h.out_n(2), 4)).await);
    assert!(!r.from_cache);
    assert!(fx.get_requests().len() > gets);
    assert_eq!(std::fs::read(&r.path).expect("read"), v2);
    // Both versions are now cached; the index points the source at the new one.
    assert_eq!(h.store.list_blobs().expect("blobs").len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expected_digest_in_cache_needs_no_network_at_all() {
    let data = pattern(SIZE, 4);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::with_cache(test_config(), CacheMode::On);
    done(h.download(&request(&fx.url("/file"), &h.out_n(1), 4)).await);
    let before = fx.log().len();

    // A different URL (a redirect to the same bytes) but the digest is known.
    let mut req = request(&fx.url("/redir2"), &h.out_n(2), 4);
    req.expect = Some(Digest::new(HashAlgo::Sha256, &sha256_hex(&data)).expect("digest"));
    let r = done(h.download(&req).await);
    assert!(r.from_cache);
    assert_eq!(r.verified, Some(true));
    assert_eq!(std::fs::read(&r.path).expect("read"), data);
    assert_eq!(fx.log().len(), before, "not a single request");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cache_only_job_keeps_the_blob() {
    let data = pattern(SIZE, 5);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::with_cache(test_config(), CacheMode::On);
    let mut req = request(&fx.url("/file"), &h.out(), 4);
    req.dest = Destination::CacheOnly;
    let r = done(h.download(&req).await);
    assert!(r.path.starts_with(h.dir.path().join("cache").join("blobs")));
    assert_eq!(std::fs::read(&r.path).expect("read"), data);
    assert!(!h.out().exists(), "no destination directory was created");

    // Without a cache, a cache-only job is refused (and fails permanently).
    let plain = Harness::new(test_config());
    let out = plain.download(&req).await;
    assert!(matches!(out, JobOutcome::Failed(_)), "{out:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cache_off_moves_and_indexes_in_place() {
    let data = pattern(SIZE, 6);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::with_cache(test_config(), CacheMode::Off);
    let r1 = done(h.download(&request(&fx.url("/file"), &h.out_n(1), 4)).await);
    assert_eq!(std::fs::read(&r1.path).expect("read"), data);
    let blobs = h.store.list_blobs().expect("blobs");
    assert_eq!(blobs.len(), 1);
    let gets = fx.get_requests().len();
    let r2 = done(h.download(&request(&fx.url("/file"), &h.out_n(2), 4)).await);
    assert!(r2.from_cache);
    assert_eq!(fx.get_requests().len(), gets);
    assert_eq!(std::fs::read(&r2.path).expect("read"), data);

    if blobs[0].in_place {
        // The user deletes the indexed file: the entry is dropped and we download again.
        std::fs::remove_file(&r1.path).expect("rm");
        let r3 = done(h.download(&request(&fx.url("/file"), &h.out_n(3), 4)).await);
        assert!(!r3.from_cache);
        assert!(fx.get_requests().len() > gets);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn submit_checked_reuses_only_an_unchanged_source() {
    let v1 = pattern(SIZE, 7);
    let v2 = pattern(SIZE, 8);
    let fx = Fixture::start(vec![v1.clone(), v2.clone()], Behavior::default()).await;
    let h = Harness::with_cache(test_config(), CacheMode::On);
    let req = request(&fx.url("/file"), &h.out(), 4);
    let first = h.engine.submit_checked(&req, false).await.expect("submit");
    let r1 = done(h.run(first.id).await);

    // Unchanged: the finished job is returned as is.
    let again = h.engine.submit_checked(&req, false).await.expect("submit");
    assert_eq!(again.id, first.id);
    assert_eq!(again.state, JobState::Done);

    // Source changed: a new job, which downloads the new version.
    fx.set_version(1);
    let fresh = h.engine.submit_checked(&req, false).await.expect("submit");
    assert_ne!(fresh.id, first.id);
    let r2 = done(h.run(fresh.id).await);
    assert!(!r2.from_cache);
    assert_eq!(std::fs::read(&r2.path).expect("read"), v2);
    assert_ne!(r1.sha256, r2.sha256);
}
