//! Driver tests on a closed local swarm: two sessions on 127.0.0.1, no DHT,
//! no trackers, nothing leaves the machine.

use std::path::Path;
use std::time::Duration;

use ndm_torrent::{
    AddRequest, Phase, TorrentConfig, TorrentDriver, TorrentSession, TorrentSource,
    create_torrent_file,
};

/// Deterministic, incompressible-ish data.
pub fn data(seed: u8, len: usize) -> Vec<u8> {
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

fn write_pack(root: &Path) -> std::path::PathBuf {
    let pack = root.join("pack");
    std::fs::create_dir_all(pack.join("sub")).expect("dirs");
    std::fs::write(pack.join("a.bin"), data(1, 200_000)).expect("a");
    std::fs::write(pack.join("sub/b.bin"), data(2, 150_000)).expect("b");
    std::fs::write(pack.join("c.txt"), data(3, 40_000)).expect("c");
    pack
}

async fn wait_phase(s: &TorrentSession, hash: &str, want: Phase) -> ndm_torrent::Status {
    let mut last = s.status(hash).await.expect("status");
    for _ in 0..400 {
        last = s.status(hash).await.expect("status");
        if last.phase == want {
            return last;
        }
        assert_ne!(last.phase, Phase::Error, "{:?}", last.error);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {want:?}; last status {last:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_swarm_select_files_and_finish() {
    let tmp = tempfile::tempdir().expect("tmp");
    let seed_root = tmp.path().join("seed");
    let pack = write_pack(&seed_root);
    let (torrent, hash) = create_torrent_file(&pack, Some(16384))
        .await
        .expect("create");

    // The seeder: the data is already in place, so it verifies and serves.
    let seeder = TorrentSession::new(TorrentConfig::local(tmp.path().join("s-state")))
        .await
        .expect("seeder");
    let seed_req = AddRequest {
        source: TorrentSource::File(torrent.clone()),
        output_dir: seed_root.clone(),
        only_files: None,
        peers: Vec::new(),
        metadata_timeout: Duration::from_secs(10),
        limits: ndm_torrent::Limits::default(),
    };
    let md = seeder.add(&seed_req).await.expect("seed add");
    assert_eq!(md.info.info_hash, hash);
    assert_eq!(md.info.name, "pack");
    assert_eq!(md.info.files.len(), 3);
    wait_phase(&seeder, &hash, Phase::Finished).await;
    let seed_addr = seeder.listen_addr().expect("listen addr");

    // The downloader takes a.bin and c.txt only (file order is the library's choice).
    let index = |p: &str| md.info.files.iter().find(|f| f.path == p).expect(p).index;
    let (a, b, c) = (index("a.bin"), index("sub/b.bin"), index("c.txt"));
    let dl_root = tmp.path().join("dl");
    let leech = TorrentSession::new(TorrentConfig::local(tmp.path().join("l-state")))
        .await
        .expect("leech");
    let req = AddRequest {
        source: TorrentSource::File(torrent),
        output_dir: dl_root.clone(),
        only_files: Some(vec![a, c]),
        peers: vec![seed_addr],
        metadata_timeout: Duration::from_secs(10),
        limits: ndm_torrent::Limits::default(),
    };
    let md = leech.add(&req).await.expect("add");
    let mut want = vec![a, c];
    want.sort_unstable();
    assert_eq!(md.info.selected_indices(), want);
    let st = wait_phase(&leech, &hash, Phase::Finished).await;
    assert_eq!(st.total, 200_000 + 40_000);
    assert!(st.live.peers <= 1);
    assert_eq!(st.live.file_done.len(), 3);
    assert_eq!(st.live.file_done[a as usize], 200_000);
    assert_eq!(
        std::fs::read(dl_root.join("pack/a.bin")).expect("a"),
        data(1, 200_000)
    );
    assert_eq!(
        std::fs::read(dl_root.join("pack/c.txt")).expect("c"),
        data(3, 40_000)
    );
    assert!(st.live.piece_map.iter().any(|&c| c > 0));

    // Select the third file as well.
    leech.select_files(&hash, &[a, b, c]).await.expect("select");
    let st = wait_phase(&leech, &hash, Phase::Finished).await;
    assert_eq!(st.total, 390_000);
    assert_eq!(
        std::fs::read(dl_root.join("pack/sub/b.bin")).expect("b"),
        data(2, 150_000)
    );

    // Removing keeps the data unless asked.
    leech.remove(&hash, false).await.expect("remove");
    assert!(leech.status(&hash).await.is_err());
    assert!(dl_root.join("pack/a.bin").exists());
    leech.shutdown().await;
    seeder.shutdown().await;
}

async fn seed(
    tmp: &Path,
    up_bps: Option<u32>,
) -> (TorrentSession, Vec<u8>, String, std::net::SocketAddr) {
    let seed_root = tmp.join("seed");
    let pack = write_pack(&seed_root);
    let (torrent, hash) = create_torrent_file(&pack, Some(16384))
        .await
        .expect("create");
    let mut cfg = TorrentConfig::local(tmp.join("s-state"));
    cfg.limits.up_bps = up_bps;
    let seeder = TorrentSession::new(cfg).await.expect("seeder");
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
        .expect("seed add");
    wait_phase(&seeder, &hash, Phase::Finished).await;
    let addr = seeder.listen_addr().expect("addr");
    (seeder, torrent, hash, addr)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn magnet_link_resolves_its_metadata_from_a_direct_peer() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (seeder, _torrent, hash, addr) = seed(tmp.path(), None).await;
    let leech = TorrentSession::new(TorrentConfig::local(tmp.path().join("l-state")))
        .await
        .expect("leech");
    let req = AddRequest {
        source: TorrentSource::Magnet(format!("magnet:?xt=urn:btih:{hash}&dn=pack")),
        output_dir: tmp.path().join("dl"),
        only_files: None,
        peers: vec![addr],
        metadata_timeout: Duration::from_secs(10),
        limits: ndm_torrent::Limits::default(),
    };
    let md = leech.add(&req).await.expect("add magnet");
    assert_eq!(md.info.files.len(), 3);
    assert_eq!(md.info.name, "pack");
    assert!(!md.metainfo.is_empty());
    wait_phase(&leech, &hash, Phase::Finished).await;
    assert_eq!(
        std::fs::read(tmp.path().join("dl/pack/a.bin")).expect("a"),
        data(1, 200_000)
    );
    // Without any peer the metadata never arrives and the add times out.
    let lonely = AddRequest {
        peers: Vec::new(),
        metadata_timeout: Duration::from_millis(500),
        limits: ndm_torrent::Limits::default(),
        output_dir: tmp.path().join("dl2"),
        ..req
    };
    let l2 = TorrentSession::new(TorrentConfig::local(tmp.path().join("l2-state")))
        .await
        .expect("l2");
    let err = l2.add(&lonely).await.expect_err("no peer, no metadata");
    eprintln!("lonely magnet: {err}");
    leech.shutdown().await;
    seeder.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_session_resumes_from_the_data_on_disk() {
    let tmp = tempfile::tempdir().expect("tmp");
    // 100 kB/s: the 390 kB torrent takes about four seconds.
    let (seeder, torrent, hash, addr) = seed(tmp.path(), Some(100_000)).await;
    let req = AddRequest {
        source: TorrentSource::File(torrent),
        output_dir: tmp.path().join("dl"),
        only_files: None,
        peers: vec![addr],
        metadata_timeout: Duration::from_secs(10),
        limits: ndm_torrent::Limits::default(),
    };
    let first = TorrentSession::new(TorrentConfig::local(tmp.path().join("l-state")))
        .await
        .expect("first");
    first.add(&req).await.expect("add");
    let mut before = 0;
    for _ in 0..200 {
        before = first.status(&hash).await.expect("status").done;
        if before >= 120_000 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        (120_000..390_000).contains(&before),
        "done before the kill: {before}"
    );
    first.shutdown().await;
    drop(first);

    let second = TorrentSession::new(TorrentConfig::local(tmp.path().join("l-state2")))
        .await
        .expect("second");
    second.add(&req).await.expect("re-add");
    let st = wait_phase(&second, &hash, Phase::Finished).await;
    assert_eq!(st.total, 390_000);
    // What was already verified on disk was not fetched again.
    assert!(
        st.fetched <= 390_000 - before + 2 * 16_384,
        "fetched {} after resuming from {before}",
        st.fetched
    );
    assert_eq!(
        std::fs::read(tmp.path().join("dl/pack/sub/b.bin")).expect("b"),
        data(2, 150_000)
    );
    second.shutdown().await;
    seeder.shutdown().await;
}
