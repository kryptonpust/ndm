//! v2 / hybrid torrents, per-torrent speed limits and fast resume, on a closed
//! local swarm (127.0.0.1, no DHT, no trackers).

use std::path::Path;
use std::time::{Duration, Instant};

use ndm_torrent::{
    AddRequest, Limits, Phase, Status, TorrentConfig, TorrentDriver, TorrentError, TorrentSession,
    TorrentSource, create_torrent_file,
};
use ndm_types::torrent::{V2_ONLY, metainfo_hashes};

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

fn req(source: TorrentSource, out: &Path, peers: Vec<std::net::SocketAddr>) -> AddRequest {
    AddRequest {
        source,
        output_dir: out.to_path_buf(),
        only_files: None,
        peers,
        metadata_timeout: Duration::from_secs(10),
        limits: Limits::default(),
    }
}

async fn wait_phase(s: &TorrentSession, hash: &str, want: Phase) -> Status {
    let mut last = s.status(hash).await.expect("status");
    for _ in 0..600 {
        last = s.status(hash).await.expect("status");
        if last.phase == want {
            return last;
        }
        assert_ne!(last.phase, Phase::Error, "{:?}", last.error);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {want:?}; last status {last:?}");
}

/// A single-file v1 torrent of `len` bytes: (bytes, info-hash).
async fn single_file(root: &Path, len: usize) -> (Vec<u8>, String) {
    std::fs::create_dir_all(root).expect("dir");
    let file = root.join("one.bin");
    std::fs::write(&file, data(7, len)).expect("write");
    create_torrent_file(&file, Some(16384))
        .await
        .expect("create")
}

/// Turn a single-file v1 torrent into a BEP 52 hybrid one: add `meta version`
/// and a `file tree` to the info dictionary (the v1 layer stays as it is).
/// The piece roots are fake; librqbit does not look at them, and neither do we.
fn make_hybrid(v1: &[u8], name: &str, len: usize) -> Vec<u8> {
    let find = |hay: &[u8], needle: &[u8]| {
        hay.windows(needle.len())
            .position(|w| w == needle)
            .expect("needle")
    };
    let info_at = find(v1, b"4:infod") + 7;
    let length_at = info_at + find(&v1[info_at..], b"6:length");
    let name_at = info_at + find(&v1[info_at..], b"4:name");
    let mut tree = format!(
        "9:file treed{}:{name}d0:d6:lengthi{len}e11:pieces root32:",
        name.len()
    )
    .into_bytes();
    tree.extend_from_slice(&[0xab; 32]);
    tree.extend_from_slice(b"eee");
    let mut out = v1[..length_at].to_vec();
    out.extend_from_slice(&tree);
    out.extend_from_slice(&v1[length_at..name_at]);
    out.extend_from_slice(b"12:meta versioni2e");
    out.extend_from_slice(&v1[name_at..]);
    out
}

fn v2_only(name: &str, len: usize) -> Vec<u8> {
    let mut b = format!(
        "d4:infod9:file treed{}:{name}d0:d6:lengthi{len}e11:pieces root32:",
        name.len()
    )
    .into_bytes();
    b.extend_from_slice(&[0xcd; 32]);
    b.extend_from_slice(
        format!(
            "eee12:meta versioni2e4:name{}:{name}12:piece lengthi16384eee",
            name.len()
        )
        .as_bytes(),
    );
    b
}

async fn session(tmp: &Path, name: &str) -> TorrentSession {
    TorrentSession::new(TorrentConfig::local(tmp.join(name)))
        .await
        .expect("session")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hybrid_torrent_downloads_through_its_v1_layer_and_records_the_v2_hash() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (v1, v1_hash) = single_file(&tmp.path().join("seed"), 150_000).await;
    let hybrid = make_hybrid(&v1, "one.bin", 150_000);
    let hashes = metainfo_hashes(&hybrid).expect("hybrid is accepted");
    assert_ne!(
        hashes.v1, v1_hash,
        "the v2 keys are part of the info dictionary"
    );
    let v2 = hashes.v2.clone().expect("v2 hash");
    assert_eq!(v2.len(), 64);

    let seeder = session(tmp.path(), "s").await;
    let md = seeder
        .add(&req(
            TorrentSource::File(hybrid.clone()),
            &tmp.path().join("seed"),
            vec![],
        ))
        .await
        .expect("seed add");
    assert_eq!(md.info.info_hash, hashes.v1);
    assert_eq!(md.info.info_hash_v2.as_deref(), Some(v2.as_str()));
    wait_phase(&seeder, &hashes.v1, Phase::Finished).await;
    let addr = seeder.listen_addr().expect("addr");

    // By file.
    let leech = session(tmp.path(), "l").await;
    let md = leech
        .add(&req(
            TorrentSource::File(hybrid.clone()),
            &tmp.path().join("dl"),
            vec![addr],
        ))
        .await
        .expect("add hybrid file");
    assert_eq!(md.info.files.len(), 1);
    wait_phase(&leech, &hashes.v1, Phase::Finished).await;
    assert_eq!(
        std::fs::read(tmp.path().join("dl/one.bin")).expect("read"),
        data(7, 150_000)
    );

    // By a hybrid magnet link: the metadata comes from the swarm, the v2 hash from the metadata.
    let leech2 = session(tmp.path(), "l2").await;
    let magnet = format!(
        "magnet:?xt=urn:btih:{}&xt=urn:btmh:1220{v2}&dn=one.bin",
        hashes.v1
    );
    let md = leech2
        .add(&req(
            TorrentSource::Magnet(magnet),
            &tmp.path().join("dl2"),
            vec![addr],
        ))
        .await
        .expect("add hybrid magnet");
    assert_eq!(md.info.info_hash_v2.as_deref(), Some(v2.as_str()));
    wait_phase(&leech2, &hashes.v1, Phase::Finished).await;
    assert_eq!(
        std::fs::read(tmp.path().join("dl2/one.bin")).expect("read"),
        data(7, 150_000)
    );
    for s in [&leech, &leech2, &seeder] {
        s.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_v2_only_torrent_is_refused_in_words() {
    let tmp = tempfile::tempdir().expect("tmp");
    let s = session(tmp.path(), "s").await;
    let file = v2_only("one.bin", 100_000);
    let magnet = format!("magnet:?xt=urn:btmh:1220{}&dn=x", "ab".repeat(32));
    for source in [TorrentSource::File(file), TorrentSource::Magnet(magnet)] {
        let r = req(source, tmp.path(), vec![]);
        for res in [s.inspect(&r).await, s.add(&r).await] {
            match res {
                Err(TorrentError::Invalid(m)) => assert_eq!(m, V2_ONLY),
                other => panic!("expected the v2 refusal, got {other:?}"),
            }
        }
    }
    s.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fast_resume_skips_the_check_and_a_changed_file_forces_it() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (torrent, hash) = single_file(&tmp.path().join("seed"), 400_000).await;
    let seeder = session(tmp.path(), "s").await;
    seeder
        .add(&req(
            TorrentSource::File(torrent.clone()),
            &tmp.path().join("seed"),
            vec![],
        ))
        .await
        .expect("seed add");
    wait_phase(&seeder, &hash, Phase::Finished).await;
    let addr = seeder.listen_addr().expect("addr");

    let dl = tmp.path().join("dl");
    let r = req(TorrentSource::File(torrent), &dl, vec![addr]);
    let leech = session(tmp.path(), "l").await;
    leech.add(&r).await.expect("add");
    wait_phase(&leech, &hash, Phase::Finished).await;
    assert_eq!(leech.fast_resume_offers(), 0, "nothing was saved yet");

    // Leave, come back with the files untouched: the saved bitfield is used,
    // and nothing is fetched again.
    leech.remove(&hash, false).await.expect("remove");
    leech.add(&r).await.expect("re-add");
    assert_eq!(leech.fast_resume_offers(), 1);
    let st = wait_phase(&leech, &hash, Phase::Finished).await;
    assert_eq!(st.done, 400_000);
    assert_eq!(st.fetched, 0);

    // Leave again; a file changes behind our back (same size, new content and time).
    leech.remove(&hash, false).await.expect("remove");
    let file = dl.join("one.bin");
    let mut bytes = std::fs::read(&file).expect("read");
    bytes[200_000] ^= 0xff;
    std::fs::write(&file, &bytes).expect("tamper");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .expect("open")
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
        .expect("mtime");
    leech.add(&r).await.expect("re-add");
    assert_eq!(
        leech.fast_resume_offers(),
        1,
        "no new offer: the files do not match"
    );
    let st = wait_phase(&leech, &hash, Phase::Finished).await;
    assert!(st.fetched >= 16_384, "the damaged piece was fetched again");
    assert_eq!(std::fs::read(&file).expect("read"), data(7, 400_000));

    // A truncated file is not trusted either.
    leech.remove(&hash, false).await.expect("remove");
    let f = std::fs::File::options()
        .write(true)
        .open(&file)
        .expect("open");
    f.set_len(300_000).expect("truncate");
    drop(f);
    leech.add(&r).await.expect("re-add");
    assert_eq!(leech.fast_resume_offers(), 1);
    wait_phase(&leech, &hash, Phase::Finished).await;
    assert_eq!(std::fs::read(&file).expect("read"), data(7, 400_000));
    leech.shutdown().await;
    seeder.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_torrents_own_limit_slows_it_and_can_change_while_it_runs() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (torrent, hash) = single_file(&tmp.path().join("seed"), 400_000).await;
    let seeder = session(tmp.path(), "s").await;
    seeder
        .add(&req(
            TorrentSource::File(torrent.clone()),
            &tmp.path().join("seed"),
            vec![],
        ))
        .await
        .expect("seed add");
    wait_phase(&seeder, &hash, Phase::Finished).await;
    let addr = seeder.listen_addr().expect("addr");

    // Too small a limit is refused (librqbit's limiter works in 16 KiB blocks).
    let leech = session(tmp.path(), "l").await;
    let mut r = req(
        TorrentSource::File(torrent),
        &tmp.path().join("dl"),
        vec![addr],
    );
    r.limits.down_bps = Some(1000);
    assert!(matches!(leech.add(&r).await, Err(TorrentError::Invalid(_))));

    // 16 KiB/s: after a short while it is far from done.
    r.limits.down_bps = Some(16_384);
    leech.add(&r).await.expect("add");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let st = leech.status(&hash).await.expect("status");
    assert!(
        st.done < 150_000 && st.phase == Phase::Downloading,
        "throttled: {} of {}",
        st.done,
        st.total
    );
    let before = st.fetched;

    // Lift the limit while it runs: it finishes at once, and its counters carry over.
    assert!(
        leech
            .set_torrent_limits(
                &hash,
                Limits {
                    down_bps: Some(100),
                    up_bps: None
                }
            )
            .await
            .is_err()
    );
    leech
        .set_torrent_limits(&hash, Limits::default())
        .await
        .expect("lift");
    let started = Instant::now();
    let st = wait_phase(&leech, &hash, Phase::Finished).await;
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(st.fetched >= before, "fetched {} < {before}", st.fetched);
    assert!(
        leech.fast_resume_offers() >= 1,
        "the restart did not re-check everything"
    );
    assert_eq!(
        std::fs::read(tmp.path().join("dl/one.bin")).expect("read"),
        data(7, 400_000)
    );
    // An unknown torrent is an error the engine can tell apart.
    assert!(matches!(
        leech
            .set_torrent_limits(&"00".repeat(20), Limits::default())
            .await,
        Err(TorrentError::Unknown(_))
    ));
    leech.shutdown().await;
    seeder.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_limit_applies_to_the_seeder_of_that_torrent() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (torrent, hash) = single_file(&tmp.path().join("seed"), 400_000).await;
    let seeder = session(tmp.path(), "s").await;
    let mut sr = req(
        TorrentSource::File(torrent.clone()),
        &tmp.path().join("seed"),
        vec![],
    );
    sr.limits.up_bps = Some(65_536);
    seeder.add(&sr).await.expect("seed add");
    wait_phase(&seeder, &hash, Phase::Finished).await;
    let addr = seeder.listen_addr().expect("addr");
    let leech = session(tmp.path(), "l").await;
    let started = Instant::now();
    leech
        .add(&req(
            TorrentSource::File(torrent),
            &tmp.path().join("dl"),
            vec![addr],
        ))
        .await
        .expect("add");
    wait_phase(&leech, &hash, Phase::Finished).await;
    // 400 kB at 64 KiB/s with a 64 KiB burst: at least about five seconds.
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "took {:?}",
        started.elapsed()
    );
    leech.shutdown().await;
    seeder.shutdown().await;
}

/// A v1 multi-file torrent with a BEP 47 padding file between `a.bin` and
/// `b.bin` (what hybrid v1+v2 torrents carry): the pad is part of the piece
/// stream but never on disk. Returns the `.torrent` bytes.
fn padded_torrent(a: &[u8], b: &[u8]) -> Vec<u8> {
    use sha1::{Digest, Sha1};
    const PIECE: usize = 16384;
    let pad = PIECE - a.len() % PIECE;
    let mut stream = a.to_vec();
    stream.extend(std::iter::repeat_n(0u8, pad));
    stream.extend_from_slice(b);
    let pieces: Vec<u8> = stream
        .chunks(PIECE)
        .flat_map(|c| Sha1::digest(c).to_vec())
        .collect();
    let mut t = format!(
        "d4:infod5:filesld6:lengthi{}e4:pathl5:a.binee\
         d4:attr1:p6:lengthi{pad}e4:pathl4:.pad{}:{pad}eed6:lengthi{}e4:pathl5:b.binee\
         e4:name3:pad12:piece lengthi{PIECE}e6:pieces{}:",
        a.len(),
        pad.to_string().len(),
        b.len(),
        pieces.len()
    )
    .into_bytes();
    t.extend_from_slice(&pieces);
    t.extend_from_slice(b"ee");
    t
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn padding_files_are_hidden_and_indices_stay_the_librarys() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (a, b) = (data(11, 20_000), data(12, 10_000));
    let torrent = padded_torrent(&a, &b);
    let hash = ndm_types::torrent::info_hash_of_metainfo(&torrent).expect("hash");
    let seed_root = tmp.path().join("seed");
    std::fs::create_dir_all(seed_root.join("pad")).expect("dir");
    std::fs::write(seed_root.join("pad/a.bin"), &a).expect("a");
    std::fs::write(seed_root.join("pad/b.bin"), &b).expect("b");
    let seeder = session(tmp.path(), "s").await;
    let md = seeder
        .add(&req(
            TorrentSource::File(torrent.clone()),
            &seed_root,
            vec![],
        ))
        .await
        .expect("seed add");
    // The pad (library index 1) is not listed; the indices of the real files are the library's.
    let listed: Vec<(u32, &str)> = md
        .info
        .files
        .iter()
        .map(|f| (f.index, f.path.as_str()))
        .collect();
    assert_eq!(listed, [(0, "a.bin"), (2, "b.bin")]);
    assert_eq!(md.info.total_size, 30_000);
    let st = wait_phase(&seeder, &hash, Phase::Finished).await;
    assert_eq!(st.total, 30_000, "the pad is not counted");
    let addr = seeder.listen_addr().expect("addr");

    // Take only b.bin (index 2), then add a.bin (index 0).
    let leech = session(tmp.path(), "l").await;
    let mut r = req(
        TorrentSource::File(torrent),
        &tmp.path().join("dl"),
        vec![addr],
    );
    r.only_files = Some(vec![2]);
    let md = leech.add(&r).await.expect("add");
    assert_eq!(md.info.selected_indices(), [2]);
    let st = wait_phase(&leech, &hash, Phase::Finished).await;
    assert_eq!(st.total, 10_000);
    assert_eq!(st.live.file_done[2], 10_000);
    assert_eq!(
        std::fs::read(tmp.path().join("dl/pad/b.bin")).expect("b"),
        b
    );
    leech.select_files(&hash, &[0, 2]).await.expect("select");
    let st = wait_phase(&leech, &hash, Phase::Finished).await;
    assert_eq!(st.total, 30_000);
    assert_eq!(
        std::fs::read(tmp.path().join("dl/pad/a.bin")).expect("a"),
        a
    );
    assert!(
        !tmp.path().join("dl/pad/.pad").exists(),
        "a padding file is never written"
    );
    leech.shutdown().await;
    seeder.shutdown().await;
}
