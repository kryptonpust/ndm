//! The source over real HTTP, on the loopback interface and in real time.
#![allow(clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::server::Server;
use common::*;
use futures::TryStreamExt;
use ndm_engine::EngineConfig;
use ndm_swarm::*;
use url::Url;

fn seed(url: &Url, line: &str) -> HttpSeed {
    let cfg = EngineConfig {
        no_proxy: true,
        backoff_min: Duration::from_millis(10),
        ..EngineConfig::default()
    };
    let headers = [("x-line".to_owned(), line.to_owned())];
    HttpSeed::new(&cfg, url.clone(), &headers).expect("seed")
}

async fn fetch(s: &HttpSeed, source: &Source, a: u64, b: u64) -> Result<Vec<u8>, SeedError> {
    let body = s.fetch(source, a..b).await?;
    body.try_fold(Vec::new(), |mut v, b| async move {
        v.extend_from_slice(&b);
        Ok(v)
    })
    .await
}

#[tokio::test]
async fn ranges_validators_and_refusals() {
    let mut server = Server::new(data(300_000));
    server.refused.insert("b".into());
    let (server, url) = server.start().await;
    let a = seed(&url, "a");
    let source = a.describe().await.expect("probe").expect("usable");
    assert_eq!((source.size(), source.etag()), (300_000, Some("\"v1\"")));
    let got = fetch(&a, &source, 1000, 200_000).await.expect("range");
    assert!(got == server.data[1000..200_000]);

    let refused = fetch(&seed(&url, "b"), &source, 0, 10).await;
    assert!(matches!(refused, Err(SeedError::Refused(_))), "{refused:?}");

    *server.etag.lock().expect("etag") = "\"v2\"".into();
    let changed = fetch(&a, &source, 0, 10).await;
    assert_eq!(changed, Err(SeedError::Changed));

    // Made for one address: never send its headers for another.
    let other = Source::new(
        "https://example.org/".parse().expect("url"),
        10,
        Some("e".into()),
        None,
    )
    .expect("source");
    let wrong = fetch(&a, &other, 0, 10).await;
    assert!(matches!(wrong, Err(SeedError::Refused(_))));
}

#[tokio::test]
async fn servers_without_ranges_are_not_for_several_devices() {
    let mut server = Server::new(data(3000));
    server.no_ranges = true;
    let (_, url) = server.start().await;
    let s = seed(&url, "a");
    assert_eq!(
        s.describe().await.expect("probe"),
        Err(ManifestError::NoRanges)
    );
    let source = Source::new(url, 3000, Some("\"v1\"".into()), None).expect("source");
    let r = fetch(&s, &source, 5, 10).await;
    assert!(matches!(r, Err(SeedError::Refused(_))), "{r:?}");
}

#[tokio::test]
async fn unreachable_servers_may_come_back() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let url: Url = format!("http://{addr}/f").parse().expect("url");
    let source = Source::new(url.clone(), 10, Some("e".into()), None).expect("source");
    let r = fetch(&seed(&url, "a"), &source, 0, 10).await;
    assert!(matches!(r, Err(SeedError::Transient { .. })), "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_devices_over_http() {
    let origin = Origin::new(6 * MIB + 5);
    let mut server = Server::new(origin.data.clone());
    server.lines.insert("a".into(), Throttle::new(8 * MIB));
    server.lines.insert("b".into(), Throttle::new(8 * MIB));
    server.refused.insert("c".into());
    let (server, url) = server.start().await;

    let source = seed(&url, "a").describe().await.expect("probe");
    let ids = [key(0).id(), key(2).id()];
    let m = Manifest::new(source.expect("usable"), PIECE, None, ids.into(), ids[0])
        .and_then(|m| m.sign(&key(0)))
        .expect("manifest");
    let d = ["a", "b", "c"]
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let mut d = Device::new(i, &origin, i as u8, &Throttle::unlimited(), i != 1);
            d.seed = Arc::new(seed(&url, line));
            // Pieces are 128 times smaller than usual: ask for more at a time, or the
            // latency makes the links slow and a second copy from the source worth it.
            d.options.sched.requests = 64;
            d.options.sched.requests_per_peer = 32;
            d
        })
        .collect::<Vec<_>>();
    let dir = tempfile::tempdir().expect("tmp");
    let mut net = Net::start(dir.path(), m, d).await;
    for d in &mut net.devices {
        let r = d.result().await.expect("report");
        assert!(r.complete);
        assert!(!r.by_device().contains_key(&key(2).id()), "it was refused");
    }
    check_file(&net.devices[0], &origin);
    check_file(&net.devices[2], &origin);
    check_clean(&net.devices[1]);
    let sent = server.sent.load(std::sync::atomic::Ordering::Relaxed);
    assert!(sent < origin.data.len() as u64 + 16 * PIECE, "{sent}");
}
