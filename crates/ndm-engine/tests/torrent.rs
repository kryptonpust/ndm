//! Torrent jobs in the engine, on a closed local swarm (127.0.0.1, no DHT, no
//! trackers): selection, receipts with per-file digests, the content-addressed
//! cache, and "leave the swarm when finished".
#![allow(missing_docs)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::{Harness, sha256_hex, test_config};
use ndm_engine::{CacheMode, JobOutcome};
use ndm_torrent::{
    AddRequest, FixedProvider, Phase, TorrentConfig, TorrentDriver, TorrentSession, TorrentSource,
    create_torrent_file,
};
use ndm_types::torrent::SeedPolicy;
use ndm_types::{JobRequest, Receipt, Source};

fn data(seed: u8, len: usize) -> Vec<u8> {
    let mut x = u32::from(seed).wrapping_mul(2_654_435_761).wrapping_add(1);
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 11) as u8
        })
        .collect()
}

struct Swarm {
    _seeder: TorrentSession,
    torrent: Vec<u8>,
    hash: String,
    addr: std::net::SocketAddr,
}

/// A seeder with a three-file torrent: `pack/a.bin`, `pack/sub/b.bin`, `pack/c.txt`.
async fn swarm(tmp: &Path) -> Swarm {
    let root = tmp.join("seed");
    let pack = root.join("pack");
    std::fs::create_dir_all(pack.join("sub")).expect("dirs");
    std::fs::write(pack.join("a.bin"), data(1, 200_000)).expect("a");
    std::fs::write(pack.join("sub/b.bin"), data(2, 150_000)).expect("b");
    std::fs::write(pack.join("c.txt"), data(3, 40_000)).expect("c");
    let (torrent, hash) = create_torrent_file(&pack, Some(16384))
        .await
        .expect("create");
    let seeder = TorrentSession::new(TorrentConfig::local(tmp.join("s-state")))
        .await
        .expect("seeder");
    seeder
        .add(&AddRequest {
            source: TorrentSource::File(torrent.clone()),
            output_dir: root,
            only_files: None,
            peers: Vec::new(),
            metadata_timeout: Duration::from_secs(10),
            limits: ndm_torrent::Limits::default(),
        })
        .await
        .expect("seed");
    for _ in 0..200 {
        if seeder.status(&hash).await.expect("st").phase == Phase::Finished {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let addr = seeder.listen_addr().expect("addr");
    Swarm {
        _seeder: seeder,
        torrent,
        hash,
        addr,
    }
}

fn expected(path: &str) -> Vec<u8> {
    match path {
        "a.bin" => data(1, 200_000),
        "sub/b.bin" => data(2, 150_000),
        "c.txt" => data(3, 40_000),
        other => panic!("unexpected file {other}"),
    }
}

async fn run_with_mode(mode: CacheMode) {
    let h = Harness::with_cache(test_config(), mode);
    let sw = swarm(h.dir.path()).await;
    let leech = Arc::new(
        TorrentSession::new(TorrentConfig::local(h.dir.path().join("l-state")))
            .await
            .expect("leech"),
    );
    h.engine.set_torrent_provider(Arc::new(FixedProvider(
        Arc::clone(&leech) as Arc<dyn TorrentDriver>
    )));

    // Take a.bin and c.txt only (by path: the library chooses the file order).
    let info = h
        .engine
        .inspect_torrent(&Source::torrent_file(&sw.torrent).expect("source"))
        .await
        .expect("inspect");
    let index = |p: &str| info.files.iter().find(|f| f.path == p).expect(p).index;
    let (a, b, c) = (index("a.bin"), index("sub/b.bin"), index("c.txt"));
    let mut src = Source::torrent_file(&sw.torrent).expect("source");
    if let Source::Torrent { select, peers, .. } = &mut src {
        *select = Some(vec![a, c]);
        peers.push(sw.addr.to_string());
    }
    let mut req = JobRequest::to_dir(src, h.out());
    req.policy.hash = Some(true); // the cache is keyed by digest
    let job = h.engine.submit(&req, false).expect("submit");
    let JobOutcome::Done(receipt) = h.run(job.id).await else {
        panic!("the torrent job did not finish");
    };

    // Receipt: info-hash, two files with correct digests, sizes add up.
    let t = receipt.torrent.as_ref().expect("torrent receipt");
    assert_eq!(t.info_hash, sw.hash);
    assert_eq!(t.name, "pack");
    assert_eq!(t.files.len(), 2);
    assert_eq!(receipt.size, 240_000);
    for f in &t.files {
        let bytes = expected(&f.path);
        assert_eq!(f.sha256, sha256_hex(&bytes), "{}", f.path);
        assert_eq!(
            f.blake3,
            blake3::hash(&bytes).to_hex().to_string(),
            "{}",
            f.path
        );
        assert_eq!(std::fs::read(&f.disk_path).expect("file"), bytes);
        assert!(
            f.disk_path
                .starts_with(h.out().join("pack").to_str().expect("utf8")),
            "{}",
            f.disk_path
        );
    }
    assert_eq!(receipt.path, h.out().join("pack"));
    assert!(receipt.bytes_downloaded > 0);

    // The unselected file is not part of the result.
    let b_path = h.out().join("pack/sub/b.bin");
    // Its length says nothing: a piece shared with the next file may stretch it.
    assert!(
        !b_path.exists() || read(&b_path) != expected("sub/b.bin"),
        "the unselected file must not be complete"
    );
    assert!(t.files.iter().all(|f| f.index != b));

    // Per-file blobs went into the cache index.
    for f in &t.files {
        let rec = h.store.find_blob(&f.blake3).expect("db").expect("blob row");
        assert_eq!(rec.size, f.size);
        assert_eq!(rec.sha256.as_deref(), Some(f.sha256.as_str()));
    }

    // Not a seeding box: the finished torrent is no longer in the session.
    assert!(
        leech.status(&sw.hash).await.is_err(),
        "the torrent must leave the swarm when the download finishes"
    );

    // Submitting the same torrent again is idempotent: the finished job comes back.
    let again = h.engine.submit(&req, false).expect("resubmit");
    assert_eq!(again.id, job.id);

    // A stored receipt round-trips with its torrent part.
    let stored: Receipt = h.store.get_receipt(job.id).expect("db").expect("receipt");
    assert_eq!(stored, receipt);
    leech.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn torrent_job_with_cache_on() {
    run_with_mode(CacheMode::On).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn torrent_job_with_cache_off_indexes_files_in_place() {
    run_with_mode(CacheMode::Off).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_without_a_driver_fails_clearly() {
    let h = Harness::new(test_config());
    let src = Source::magnet("magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a")
        .expect("magnet");
    let job = h
        .engine
        .submit(&JobRequest::to_dir(src, h.out()), false)
        .expect("submit");
    match h.run(job.id).await {
        JobOutcome::Failed(e) => assert!(e.message.contains("BitTorrent"), "{e}"),
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_torrent_cannot_target_a_file_name() {
    let h = Harness::new(test_config());
    let leech = Arc::new(
        TorrentSession::new(TorrentConfig::local(h.dir.path().join("l-state")))
            .await
            .expect("leech"),
    );
    h.engine.set_torrent_provider(Arc::new(FixedProvider(
        Arc::clone(&leech) as Arc<dyn TorrentDriver>
    )));
    let src = Source::magnet("magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a")
        .expect("magnet");
    let mut req = JobRequest::to_dir(src, h.out());
    req.dest = ndm_types::Destination::File {
        path: h.out().join("x"),
    };
    let job = h.engine.submit(&req, false).expect("submit");
    assert!(matches!(h.run(job.id).await, JobOutcome::Failed(_)));
    leech.shutdown().await;
}

/// Seeding is opt-in: with a ratio set, the finished torrent stays in the
/// swarm and uploads until the ratio is reached, then leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seeding_happens_only_when_asked_for_and_ends_at_the_ratio() {
    let h = Harness::new(test_config());
    let sw = swarm(h.dir.path()).await;
    let leech = Arc::new(
        TorrentSession::new(TorrentConfig::local(h.dir.path().join("l-state")))
            .await
            .expect("leech"),
    );
    h.engine.set_torrent_provider(Arc::new(FixedProvider(
        Arc::clone(&leech) as Arc<dyn TorrentDriver>
    )));
    // 1 % of the 390 kB torrent.
    h.engine.set_seed_policy(SeedPolicy {
        ratio_percent: Some(1),
        minutes: None,
    });
    let mut src = Source::torrent_file(&sw.torrent).expect("source");
    if let Source::Torrent { peers, .. } = &mut src {
        peers.push(sw.addr.to_string());
    }
    let job = h
        .engine
        .submit(&JobRequest::to_dir(src, h.out()), false)
        .expect("submit");
    let (tx, mut rx) = tokio::sync::watch::channel(ndm_engine::Progress::default());
    let engine = h.engine.clone();
    let id = job.id;
    let run = tokio::spawn(async move {
        engine
            .run_job(id, tokio_util::sync::CancellationToken::new(), tx)
            .await
    });

    // The download finishes, but nobody has taken anything from us yet: still seeding.
    tokio::time::timeout(
        Duration::from_secs(30),
        rx.wait_for(|p| p.phase == "seeding"),
    )
    .await
    .expect("seeding phase")
    .expect("watch");
    assert!(leech.status(&sw.hash).await.is_ok(), "still in the swarm");
    assert!(rx.borrow().torrent.as_ref().is_some_and(|t| t.seeding));

    // A third session takes the files from the engine's session.
    let third = TorrentSession::new(TorrentConfig::local(h.dir.path().join("t-state")))
        .await
        .expect("third");
    third
        .add(&AddRequest {
            source: TorrentSource::File(sw.torrent.clone()),
            output_dir: h.dir.path().join("third"),
            only_files: None,
            peers: vec![leech.listen_addr().expect("addr")],
            metadata_timeout: Duration::from_secs(10),
            limits: ndm_torrent::Limits::default(),
        })
        .await
        .expect("third add");
    let outcome = tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .expect("the job ends once the ratio is reached")
        .expect("join")
        .expect("engine");
    let JobOutcome::Done(receipt) = outcome else {
        panic!("expected Done");
    };
    let up = receipt.torrent.expect("torrent").uploaded_bytes;
    assert!(up >= 3_900, "uploaded {up} bytes");
    assert!(
        leech.status(&sw.hash).await.is_err(),
        "left the swarm after seeding"
    );
    third.shutdown().await;
    leech.shutdown().await;
}

/// One torrent lives in one folder: a second job for it waits instead of
/// sharing (and later tearing down) the first job's torrent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_torrent_in_two_jobs_makes_the_second_wait() {
    let h = Harness::new(test_config());
    let sw = swarm(h.dir.path()).await;
    let leech = Arc::new(
        TorrentSession::new(TorrentConfig::local(h.dir.path().join("l-state")))
            .await
            .expect("leech"),
    );
    h.engine.set_torrent_provider(Arc::new(FixedProvider(
        Arc::clone(&leech) as Arc<dyn TorrentDriver>
    )));
    // Seed for an hour, so the first job stays active once its download is done.
    h.engine.set_seed_policy(SeedPolicy {
        ratio_percent: None,
        minutes: Some(60),
    });
    let source = || {
        let mut src = Source::torrent_file(&sw.torrent).expect("source");
        if let Source::Torrent { peers, .. } = &mut src {
            peers.push(sw.addr.to_string());
        }
        src
    };
    let first = h
        .engine
        .submit(&JobRequest::to_dir(source(), h.out_n(1)), false)
        .expect("submit");
    let (tx, mut rx) = tokio::sync::watch::channel(ndm_engine::Progress::default());
    let cancel = tokio_util::sync::CancellationToken::new();
    let run = {
        let (engine, cancel) = (h.engine.clone(), cancel.clone());
        tokio::spawn(async move { engine.run_job(first.id, cancel, tx).await })
    };
    tokio::time::timeout(
        Duration::from_secs(30),
        rx.wait_for(|p| p.phase == "seeding"),
    )
    .await
    .expect("seeding")
    .expect("watch");

    let second = h
        .engine
        .submit(&JobRequest::to_dir(source(), h.out_n(2)), false)
        .expect("submit");
    assert_ne!(first.id, second.id);
    assert!(matches!(h.run(second.id).await, JobOutcome::Waiting(_)));
    assert_eq!(
        h.store.get_job(second.id).expect("job").state,
        ndm_types::JobState::Waiting(ndm_types::WAIT_TORRENT_ACTIVE.into())
    );

    // Stop the first (a stopped seed is not a finished download: it pauses);
    // the second can then run to the end.
    cancel.cancel();
    let out = run.await.expect("join").expect("engine");
    assert!(matches!(out, JobOutcome::Paused), "{out:?}");
    h.engine.set_seed_policy(SeedPolicy::default());
    h.store
        .set_state(second.id, &ndm_types::JobState::Queued)
        .expect("requeue");
    assert!(matches!(h.run(second.id).await, JobOutcome::Done(_)));
    leech.shutdown().await;
}

/// A job's own limit comes from its policy at the start, and can be changed
/// (or lifted) while the torrent runs; limits below what librqbit can enforce are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_torrent_jobs_limit_applies_and_follows_changes() {
    let h = Harness::new(test_config());
    let sw = swarm(h.dir.path()).await;
    let leech = Arc::new(
        TorrentSession::new(TorrentConfig::local(h.dir.path().join("l-state")))
            .await
            .expect("leech"),
    );
    h.engine.set_torrent_provider(Arc::new(FixedProvider(
        Arc::clone(&leech) as Arc<dyn TorrentDriver>
    )));
    let mut src = Source::torrent_file(&sw.torrent).expect("source");
    if let Source::Torrent { peers, .. } = &mut src {
        peers.push(sw.addr.to_string());
    }
    let mut req = JobRequest::to_dir(src, h.out());
    req.policy.max_bytes_per_sec = Some(20_000);
    let job = h.engine.submit(&req, false).expect("submit");
    let (tx, mut rx) = tokio::sync::watch::channel(ndm_engine::Progress::default());
    let cancel = tokio_util::sync::CancellationToken::new();
    let run = {
        let (engine, cancel) = (h.engine.clone(), cancel.clone());
        tokio::spawn(async move { engine.run_job(job.id, cancel, tx).await })
    };
    tokio::time::timeout(
        Duration::from_secs(30),
        rx.wait_for(|p| p.phase == "transferring" && p.bytes_done > 0),
    )
    .await
    .expect("started")
    .expect("watch");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let done = rx.borrow().bytes_done;
    assert!(
        done < 200_000,
        "still throttled after 1.5 s: {done} of 390000"
    );

    // Refused: below the floor.
    assert!(
        h.engine
            .set_job_limits(job.id, Some(100), None)
            .await
            .is_err()
    );
    assert_eq!(
        h.store
            .get_job(job.id)
            .expect("job")
            .request
            .policy
            .max_bytes_per_sec,
        Some(20_000),
        "a refused change leaves the stored policy alone"
    );
    // Lift it: the running torrent speeds up and the job finishes.
    h.engine
        .set_job_limits(job.id, None, Some(1 << 20))
        .await
        .expect("set");
    let policy = h.store.get_job(job.id).expect("job").request.policy;
    assert_eq!(
        (policy.max_bytes_per_sec, policy.max_up_bytes_per_sec),
        (None, Some(1 << 20))
    );
    let outcome = tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .expect("finished in time")
        .expect("join")
        .expect("run");
    assert!(matches!(outcome, JobOutcome::Done(_)), "{outcome:?}");
    leech.shutdown().await;
}

/// A v2-only torrent fails at once with a plain sentence, and a hybrid one downloads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v2_only_torrent_is_refused_before_any_job_exists() {
    // The refusal happens when the source is built: no job, no hang, no raw parser error.
    let magnet = format!("magnet:?xt=urn:btmh:1220{}", "ab".repeat(32));
    let err = Source::magnet(&magnet).expect_err("v2 only");
    assert_eq!(err.to_string(), ndm_types::torrent::V2_ONLY);
    let file = b"d4:infod9:file treed1:ad0:d6:lengthi3eeee12:meta versioni2e4:name1:a12:piece lengthi16384eee";
    let err = Source::torrent_file(file).expect_err("v2 only");
    assert_eq!(err.to_string(), ndm_types::torrent::V2_ONLY);
}

/// A hybrid torrent through the whole engine: the receipt carries the v2 info-hash
/// (SHA-256 of the info dictionary), next to the v1 hash the swarm knows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hybrid_torrent_ends_with_both_hashes_in_the_receipt() {
    let h = Harness::new(test_config());
    let seed_root = h.dir.path().join("seed");
    std::fs::create_dir_all(&seed_root).expect("dir");
    let file = seed_root.join("one.bin");
    std::fs::write(&file, data(7, 120_000)).expect("write");
    let (v1, _) = create_torrent_file(&file, Some(16384))
        .await
        .expect("create");
    // Make it hybrid: `meta version` and a `file tree` in the info dictionary.
    let find = |hay: &[u8], needle: &[u8]| {
        hay.windows(needle.len())
            .position(|w| w == needle)
            .expect("needle")
    };
    let info_at = find(&v1, b"4:infod") + 7;
    let length_at = info_at + find(&v1[info_at..], b"6:length");
    let name_at = info_at + find(&v1[info_at..], b"4:name");
    let mut tree = b"9:file treed7:one.bind0:d6:lengthi120000e11:pieces root32:".to_vec();
    tree.extend_from_slice(&[0xab; 32]);
    tree.extend_from_slice(b"eee");
    let mut hybrid = v1[..length_at].to_vec();
    hybrid.extend_from_slice(&tree);
    hybrid.extend_from_slice(&v1[length_at..name_at]);
    hybrid.extend_from_slice(b"12:meta versioni2e");
    hybrid.extend_from_slice(&v1[name_at..]);
    let hashes = ndm_types::torrent::metainfo_hashes(&hybrid).expect("hybrid");
    let v2 = hashes.v2.clone().expect("v2 hash");

    let seeder = TorrentSession::new(TorrentConfig::local(h.dir.path().join("s-state")))
        .await
        .expect("seeder");
    seeder
        .add(&AddRequest {
            source: TorrentSource::File(hybrid.clone()),
            output_dir: seed_root,
            only_files: None,
            peers: Vec::new(),
            metadata_timeout: Duration::from_secs(10),
            limits: ndm_torrent::Limits::default(),
        })
        .await
        .expect("seed");
    for _ in 0..200 {
        if seeder.status(&hashes.v1).await.expect("st").phase == Phase::Finished {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let addr = seeder.listen_addr().expect("addr");
    let leech = Arc::new(
        TorrentSession::new(TorrentConfig::local(h.dir.path().join("l-state")))
            .await
            .expect("leech"),
    );
    h.engine.set_torrent_provider(Arc::new(FixedProvider(
        Arc::clone(&leech) as Arc<dyn TorrentDriver>
    )));
    let mut src = Source::torrent_file(&hybrid).expect("source");
    if let Source::Torrent {
        peers, info_hash, ..
    } = &mut src
    {
        assert_eq!(*info_hash, hashes.v1, "the job is keyed by the v1 hash");
        peers.push(addr.to_string());
    }
    let job = h
        .engine
        .submit(&JobRequest::to_dir(src, h.out()), false)
        .expect("submit");
    let JobOutcome::Done(receipt) = h.run(job.id).await else {
        panic!("the hybrid torrent did not finish");
    };
    let t = receipt.torrent.expect("torrent receipt");
    assert_eq!(t.info_hash, hashes.v1);
    assert_eq!(t.info_hash_v2.as_deref(), Some(v2.as_str()));
    assert_eq!(
        std::fs::read(h.out().join("one.bin")).expect("file"),
        data(7, 120_000)
    );
    leech.shutdown().await;
    seeder.shutdown().await;
}

/// A job for the swarm's torrent (or `torrent`) that downloads from `addr`.
fn from_swarm(h: &Harness, torrent: &[u8], addr: std::net::SocketAddr) -> JobRequest {
    let mut src = Source::torrent_file(torrent).expect("source");
    if let Source::Torrent { peers, .. } = &mut src {
        peers.push(addr.to_string());
    }
    JobRequest::to_dir(src, h.out())
}

async fn leech(h: &Harness) -> Arc<TorrentSession> {
    let leech = Arc::new(
        TorrentSession::new(TorrentConfig::local(h.dir.path().join("l-state")))
            .await
            .expect("leech"),
    );
    h.engine.set_torrent_provider(Arc::new(FixedProvider(
        Arc::clone(&leech) as Arc<dyn TorrentDriver>
    )));
    leech
}

fn read(path: &std::path::Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_torrent_never_writes_over_what_is_there() {
    let h = Harness::new(test_config());
    let sw = swarm(h.dir.path()).await;
    let leech = leech(&h).await;
    let theirs = h.out().join("pack");
    std::fs::create_dir_all(&theirs).expect("dir");
    std::fs::write(theirs.join("a.bin"), "mine").expect("a");
    let job = h
        .engine
        .submit(&from_swarm(&h, &sw.torrent, sw.addr), false)
        .expect("submit");
    let JobOutcome::Done(receipt) = h.run(job.id).await else {
        panic!("not finished");
    };
    assert_eq!(read(&theirs.join("a.bin")), b"mine");
    assert!(!theirs.join("c.txt").exists());
    let ours = h.out().join("pack (1)");
    assert_eq!(receipt.path, ours);
    assert_eq!(read(&ours.join("a.bin")), expected("a.bin"));
    leech.shutdown().await;
}

#[cfg(unix)] // making a link needs a special right on Windows
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_file_whose_name_is_taken_gets_a_folder_of_its_own() {
    let h = Harness::new(test_config());
    let seed_root = h.dir.path().join("seed");
    std::fs::create_dir_all(&seed_root).expect("dir");
    let file = seed_root.join("one.bin");
    std::fs::write(&file, data(7, 120_000)).expect("write");
    let (torrent, hash) = create_torrent_file(&file, Some(16384))
        .await
        .expect("create");
    let seeder = TorrentSession::new(TorrentConfig::local(h.dir.path().join("s-state")))
        .await
        .expect("seeder");
    seeder
        .add(&AddRequest {
            source: TorrentSource::File(torrent.clone()),
            output_dir: seed_root,
            only_files: None,
            peers: Vec::new(),
            metadata_timeout: Duration::from_secs(10),
            limits: ndm_torrent::Limits::default(),
        })
        .await
        .expect("seed");
    for _ in 0..200 {
        if seeder.status(&hash).await.expect("st").phase == Phase::Finished {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let leech = leech(&h).await;
    // Taken by a link to a file elsewhere.
    let precious = h.dir.path().join("precious");
    std::fs::write(&precious, "mine").expect("write");
    std::fs::create_dir_all(h.out()).expect("out");
    std::os::unix::fs::symlink(&precious, h.out().join("one.bin")).expect("link");
    let req = from_swarm(&h, &torrent, seeder.listen_addr().expect("addr"));
    let job = h.engine.submit(&req, false).expect("submit");
    let JobOutcome::Done(receipt) = h.run(job.id).await else {
        panic!("not finished");
    };
    assert_eq!(read(&precious), b"mine");
    assert_eq!(receipt.path, h.out().join("one/one.bin"));
    assert_eq!(read(&receipt.path), data(7, 120_000));
    leech.shutdown().await;
    seeder.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paused_torrent_goes_on_where_it_was() {
    let h = Harness::new(test_config());
    let sw = swarm(h.dir.path()).await;
    let leech = leech(&h).await;
    let mut req = from_swarm(&h, &sw.torrent, sw.addr);
    req.policy.max_bytes_per_sec = Some(20_000);
    let job = h.engine.submit(&req, false).expect("submit");
    let (tx, mut rx) = tokio::sync::watch::channel(ndm_engine::Progress::default());
    let cancel = tokio_util::sync::CancellationToken::new();
    let run = {
        let (engine, cancel) = (h.engine.clone(), cancel.clone());
        tokio::spawn(async move { engine.run_job(job.id, cancel, tx).await })
    };
    tokio::time::timeout(
        Duration::from_secs(30),
        rx.wait_for(|p| p.phase == "transferring" && p.bytes_done > 0),
    )
    .await
    .expect("started")
    .expect("watch");
    cancel.cancel();
    assert!(matches!(run.await.expect("join"), Ok(JobOutcome::Paused)));
    h.engine
        .set_job_limits(job.id, None, None)
        .await
        .expect("no limit");
    h.store
        .set_state(job.id, &ndm_types::JobState::Queued)
        .expect("requeue");
    let JobOutcome::Done(receipt) = h.run(job.id).await else {
        panic!("not finished");
    };
    assert_eq!(receipt.path, h.out().join("pack"));
    assert!(!h.out().join("pack (1)").exists());
    leech.shutdown().await;
}

/// A job of an earlier version: its place is on record, with data in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recorded_place_is_used_again() {
    let h = Harness::new(test_config());
    let sw = swarm(h.dir.path()).await;
    let leech = leech(&h).await;
    let root = h.out().join("pack");
    std::fs::create_dir_all(&root).expect("dir");
    std::fs::write(root.join("a.bin"), expected("a.bin")).expect("partial");
    let job = h
        .engine
        .submit(&from_swarm(&h, &sw.torrent, sw.addr), false)
        .expect("submit");
    let resolved = ndm_types::Resolved {
        final_url: String::new(),
        size: None,
        accepts_ranges: false,
        content_type: None,
        etag: None,
        last_modified: None,
        filename: "pack".into(),
        part_path: root.clone(),
        restarts: 0,
        target: None,
        together: None,
    };
    h.store
        .save_fresh_resolution(job.id, &resolved)
        .expect("resolved");
    let JobOutcome::Done(receipt) = h.run(job.id).await else {
        panic!("not finished");
    };
    assert_eq!(receipt.path, root);
    assert!(!h.out().join("pack (1)").exists());
    leech.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_written_for_a_torrent_that_is_refused() {
    let h = Harness::new(test_config());
    let sw = swarm(h.dir.path()).await;
    let leech = leech(&h).await;
    let mut too_big = from_swarm(&h, &sw.torrent, sw.addr);
    too_big.policy.max_file_bytes = Some(1000);
    let hidden = h.dir.path().join(".profile");
    std::fs::write(&hidden, data(9, 1000)).expect("write");
    let (hidden, _) = create_torrent_file(&hidden, Some(16384))
        .await
        .expect("create");
    for (req, why) in [
        (too_big, "more than"),
        (from_swarm(&h, &hidden, sw.addr), "not allowed"),
    ] {
        let job = h.engine.submit(&req, false).expect("submit");
        let JobOutcome::Failed(e) = h.run(job.id).await else {
            panic!("expected a refusal: {why}");
        };
        assert!(e.message.contains(why), "{e}");
        assert!(!h.out().exists(), "{why}: nothing was made");
    }
    leech.shutdown().await;
}
