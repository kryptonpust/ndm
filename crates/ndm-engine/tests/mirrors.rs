//! Mirrors: parts come from every address that proves to serve the same file; a bad
//! mirror is left out, a dying address does not fail the job, and credentials stay home.
#![allow(missing_docs)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Behavior, Fixture, Harness, pattern, request, sha256_hex, test_config};
use ndm_engine::JobOutcome;
use ndm_types::JobRequest;

const LEN: usize = 4 << 20;

fn slow() -> Behavior {
    Behavior {
        chunk_delay: Duration::from_millis(5),
        ..Behavior::default()
    }
}

/// Requests for real parts (not the probe and not the samples).
fn parts(fx: &Fixture) -> usize {
    fx.get_requests()
        .iter()
        .filter_map(|e| {
            let r = e.range.as_ref()?.strip_prefix("bytes=")?.to_string();
            let (a, b) = r.split_once('-')?;
            Some(b.parse::<u64>().ok()? + 1 - a.parse::<u64>().ok()?)
        })
        .filter(|&n| n > 1 && n != 64 * 1024)
        .count()
}

async fn with_mirror(h: &Harness, a: &Arc<Fixture>, b: &Arc<Fixture>) -> JobRequest {
    let mut req = request(&a.url("/file"), &h.out(), 4);
    req.mirrors = vec![b.url("/file").parse().expect("url")];
    req
}

fn done(o: JobOutcome, data: &[u8]) {
    let JobOutcome::Done(r) = o else {
        panic!("expected Done, got {o:?}")
    };
    assert_eq!(r.sha256, sha256_hex(data));
    assert!(std::fs::read(&r.path).expect("read") == data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parts_come_from_both_and_credentials_stay_home() {
    let data = pattern(LEN, 1);
    let a = Fixture::start(vec![data.clone()], slow()).await;
    let b = Fixture::start(vec![data.clone()], slow()).await;
    let h = Harness::new(test_config());
    let mut req = with_mirror(&h, &a, &b).await;
    req.cookies.push("session=secret");
    req.headers = vec![("Authorization".into(), "Bearer secret".into())];
    done(h.download(&req).await, &data);
    assert!(
        parts(&a) > 0 && parts(&b) > 0,
        "{} {}",
        parts(&a),
        parts(&b)
    );
    assert!(a.get_requests().iter().all(|e| e.cookie.is_some()));
    assert!(b.log().iter().all(|e| e.cookie.is_none()));
    let auth = |e: &common::LogEntry| e.headers.contains_key("authorization");
    assert!(a.log().iter().all(auth));
    assert!(!b.log().iter().any(auth));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mirror_with_other_content_is_not_used() {
    let data = pattern(LEN, 2);
    let mut other = data.clone();
    other[LEN - 10] ^= 1; // same size, one byte differs near the end
    let a = Fixture::start(vec![data.clone()], slow()).await;
    let b = Fixture::start(vec![other], slow()).await;
    let h = Harness::new(test_config());
    let req = with_mirror(&h, &a, &b).await;
    done(h.download(&req).await, &data);
    assert_eq!(parts(&b), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mirror_that_is_down_changes_nothing() {
    let data = pattern(LEN, 3);
    let a = Fixture::start(vec![data.clone()], slow()).await;
    let b = Fixture::start(
        vec![data.clone()],
        Behavior {
            always_status: Some(404),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let req = with_mirror(&h, &a, &b).await;
    done(h.download(&req).await, &data);
}

/// Break `victim` once both servers have handed out parts; the job must finish.
async fn one_dies(primary_dies: bool) {
    let data = pattern(LEN, 4);
    let a = Fixture::start(vec![data.clone()], slow()).await;
    let b = Fixture::start(vec![data.clone()], slow()).await;
    let h = Harness::new(test_config());
    let req = with_mirror(&h, &a, &b).await;
    let victim = Arc::clone(if primary_dies { &a } else { &b });
    let killer = tokio::spawn({
        let (a, b) = (Arc::clone(&a), Arc::clone(&b));
        async move {
            while parts(&a) == 0 || parts(&b) == 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            victim.set(|b| {
                b.always_status = Some(404);
                b.kill_streams = true;
            });
        }
    });
    done(h.download(&req).await, &data);
    killer.await.expect("both addresses were used");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mirror_dies_half_way() {
    one_dies(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_original_address_dies_half_way() {
    one_dies(true).await;
}
