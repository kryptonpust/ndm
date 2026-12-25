//! Checksums are off by default and computed when asked for, or when something needs them.
#![allow(missing_docs)]

mod common;

use axum::Router;
use axum::routing::get;
use common::{Behavior, Fixture, Harness, pattern, sha256_hex, test_config};
use ndm_engine::{CacheMode, EngineConfig, FileChecksConfig, JobOutcome};
use ndm_types::{Destination, Digest, HashAlgo, JobRequest, PublisherCheck, Receipt};

/// A request that says nothing about checksums.
fn request(url: &str, dir: &std::path::Path, connections: u32) -> JobRequest {
    let mut r = common::request(url, dir, connections);
    r.policy.hash = None;
    r
}

fn done(o: JobOutcome) -> Receipt {
    match o {
        JobOutcome::Done(r) => r,
        o => panic!("expected Done, got {o:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn off_by_default_with_and_without_ranges() {
    let data = pattern(1 << 20, 1);
    for ignore_range in [false, true] {
        let fx = Fixture::start(
            vec![data.clone()],
            Behavior {
                ignore_range,
                ..Behavior::default()
            },
        )
        .await;
        // A cache is there, but it is keyed by digest: the file is simply saved.
        let h = Harness::with_cache(test_config(), CacheMode::On);
        let r = done(h.download(&request(&fx.url("/file"), &h.out(), 4)).await);
        assert_eq!((r.sha256.as_str(), r.blake3.as_str()), ("", ""));
        assert_eq!(r.verified, None);
        assert!(std::fs::read(&r.path).expect("read") == data);
        let json = serde_json::to_value(&r).expect("json");
        assert!(json.get("sha256").is_none(), "absent, not empty");
        // The receipt survives storage and the same request finds the job again.
        assert_eq!(h.store.get_receipt(r.job_id).expect("db"), Some(r.clone()));
        let again = h
            .engine
            .submit(&request(&fx.url("/file"), &h.out(), 4), false)
            .expect("submit");
        assert_eq!(again.id, r.job_id);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn asking_needing_or_switching_on_computes_them() {
    let data = pattern(1 << 20, 2);
    let want = sha256_hex(&data);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::with_cache(test_config(), CacheMode::On);

    let mut asked = request(&fx.url("/file?a"), &h.out_n(1), 4);
    asked.policy.hash = Some(true);
    assert_eq!(done(h.download(&asked).await).sha256, want);

    let mut expected = request(&fx.url("/file?b"), &h.out_n(2), 4);
    expected.policy.hash = Some(false); // an expected digest still has to be checked
    expected.expect = Some(Digest::new(HashAlgo::Sha256, &want).expect("digest"));
    assert_eq!(done(h.download(&expected).await).verified, Some(true));

    let mut cached = request(&fx.url("/file?c"), &h.out_n(3), 4);
    cached.dest = Destination::CacheOnly;
    assert_eq!(done(h.download(&cached).await).sha256, want);

    h.engine.set_hash_files(true);
    let on = request(&fx.url("/file?d"), &h.out_n(4), 4);
    assert_eq!(done(h.download(&on).await).sha256, want);
    let mut refused = request(&fx.url("/file?e"), &h.out_n(5), 4);
    refused.policy.hash = Some(false);
    assert_eq!(done(h.download(&refused).await).sha256, "");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_expected_digest_still_fails() {
    let fx = Fixture::start(vec![pattern(300_000, 3)], Behavior::default()).await;
    let h = Harness::new(test_config());
    let mut req = request(&fx.url("/file"), &h.out(), 4);
    req.expect = Some(Digest::new(HashAlgo::Sha256, &"0".repeat(64)).expect("digest"));
    assert!(matches!(h.download(&req).await, JobOutcome::Failed(_)));
}

/// A published checksum is still compared, and only then is the file read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_published_checksum_is_checked_without_the_setting() {
    let data = pattern(300_000, 4);
    for (published, matches) in [(sha256_hex(&data), true), ("0".repeat(64), false)] {
        let line = format!("{published}  file\n");
        let site = Router::new().route("/file.sha256", get(move || async move { line }));
        let fx = Fixture::start_with_routes(vec![data.clone()], Behavior::default(), site).await;
        let h = Harness::new(EngineConfig {
            file_checks: FileChecksConfig {
                allow_insecure_http: true,
                ..FileChecksConfig::default()
            },
            ..test_config()
        });
        let r = done(h.download(&request(&fx.url("/file"), &h.out(), 4)).await);
        match r.publisher {
            Some(PublisherCheck::ChecksumMatch { .. }) => assert!(matches),
            Some(PublisherCheck::Mismatch { .. }) => assert!(!matches),
            ref o => panic!("{o:?}"),
        }
        assert_eq!(
            r.sha256,
            sha256_hex(&data),
            "worked out on the way, so kept"
        );
    }
}

/// `git hash-object` of the content.
fn git_id(data: &[u8]) -> String {
    use sha1::Digest as _;
    let mut h = sha1::Sha1::new();
    h.update(format!("blob {}\0", data.len()));
    h.update(data);
    hex::encode(h.finalize())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_git_id_is_checked_without_other_checksums() {
    assert_eq!(
        git_id(b"hello\n"),
        "ce013625030ba8dba906f756967f9e9ca394464a"
    );
    let data = pattern(300_000, 5);
    for no_length in [false, true] {
        let behavior = Behavior {
            no_length,
            ..Behavior::default()
        };
        let fx = Fixture::start(vec![data.clone()], behavior).await;
        let h = Harness::with_cache(test_config(), CacheMode::On);
        let mut req = request(&fx.url("/file"), &h.out_n(1), 4);
        req.expect = Some(Digest::new(HashAlgo::GitSha1, &git_id(&data)).expect("digest"));
        let r = done(h.download(&req).await);
        assert_eq!((r.verified, r.sha256.as_str()), (Some(true), ""));

        req.dest = Destination::Dir { path: h.out_n(2) };
        req.expect = Some(Digest::new(HashAlgo::GitSha1, &"0".repeat(40)).expect("digest"));
        assert!(matches!(h.download(&req).await, JobOutcome::Failed(_)));
    }
    assert!(Digest::new(HashAlgo::GitSha1, &"0".repeat(64)).is_err());
}

/// The cache finds such a file by its address; the id is compared again there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cached_file_must_have_the_git_id_too() {
    let data = pattern(300_000, 6);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let h = Harness::with_cache(test_config(), CacheMode::On);
    let mut req = request(&fx.url("/file"), &h.out_n(1), 4);
    req.policy.hash = Some(true);
    done(h.download(&req).await);
    req.dest = Destination::Dir { path: h.out_n(2) };
    req.expect = Some(Digest::new(HashAlgo::GitSha1, &git_id(&data)).expect("digest"));
    let r = done(h.download(&req).await);
    assert_eq!((r.from_cache, r.verified), (true, Some(true)));
    req.dest = Destination::Dir { path: h.out_n(3) };
    req.expect = Some(Digest::new(HashAlgo::GitSha1, &"0".repeat(40)).expect("digest"));
    assert!(matches!(h.download(&req).await, JobOutcome::Failed(_)));
}
