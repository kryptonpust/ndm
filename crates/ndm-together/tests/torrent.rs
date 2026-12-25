//! A torrent with the help of another device: two or three devices in one process, each
//! with its own engine, mesh node and torrent session, and for each a seeder of its own
//! with a limited upload, which stands for its internet line. Everything on 127.0.0.1.
//! No test asserts how long something takes: the computer may be busy.
#![allow(missing_docs, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use ndm_engine::JobOutcome;
use ndm_together::{Config, Together};
use ndm_torrent::{
    AddRequest, FixedProvider, Limits, Phase, TorrentConfig, TorrentDriver, TorrentSession,
    TorrentSource, create_torrent_file,
};
use ndm_types::{JobId, JobRequest, Source};

/// These tests measure speeds: one at a time.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What a seeder gives away, in bytes per second.
const LINE: u32 = 4 << 20;

struct Swarm {
    _dir: tempfile::TempDir,
    torrent: Vec<u8>,
    hash: String,
    seeders: Vec<TorrentSession>,
    /// Path inside the torrent's folder (or its name) and content.
    files: Vec<(PathBuf, Vec<u8>)>,
}

impl Swarm {
    fn at(&self, i: usize) -> SocketAddr {
        self.seeders[i].listen_addr().expect("addr")
    }

    async fn uploaded(&self, i: usize) -> u64 {
        self.seeders[i]
            .status(&self.hash)
            .await
            .expect("status")
            .live
            .uploaded
    }

    fn size(&self) -> u64 {
        self.files.iter().map(|(_, d)| d.len() as u64).sum()
    }
}

/// Seeders of one file of `mib` MiB (`sizes` has one entry), or of a folder with several.
async fn swarm(sizes: &[usize], seeders: usize, private: bool) -> Swarm {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path().join("seed");
    let mut files = Vec::new();
    let what = if sizes.len() == 1 {
        root.join("file.bin")
    } else {
        root.join("pack")
    };
    for (i, mib) in sizes.iter().enumerate() {
        let name = if sizes.len() == 1 {
            PathBuf::from("file.bin")
        } else {
            Path::new("pack").join(format!("{i}.bin"))
        };
        let path = root.join(&name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        let content = data(mib * MIB + 1000 + i).to_vec();
        std::fs::write(&path, &content).expect("write");
        files.push((name, content));
    }
    let (mut torrent, mut hash) = create_torrent_file(&what, Some(1 << 18))
        .await
        .expect("torrent");
    if private {
        // The info dictionary comes last: put the flag at its end.
        let at = torrent.len() - 2;
        torrent.splice(at..at, *b"7:privatei1e");
        hash = ndm_types::torrent::info_hash_of_metainfo(&torrent).expect("hash");
    }
    let mut out = Vec::new();
    for i in 0..seeders {
        let mut cfg = TorrentConfig::local(dir.path().join(format!("s{i}")));
        cfg.limits.up_bps = Some(LINE);
        let s = TorrentSession::new(cfg).await.expect("seeder");
        s.add(&AddRequest {
            source: TorrentSource::File(torrent.clone()),
            output_dir: root.clone(),
            only_files: None,
            peers: Vec::new(),
            metadata_timeout: Duration::from_secs(10),
            limits: Limits::default(),
        })
        .await
        .expect("seed");
        while s.status(&hash).await.expect("status").phase != Phase::Finished {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        out.push(s);
    }
    Swarm {
        _dir: dir,
        torrent,
        hash,
        seeders: out,
        files,
    }
}

/// Timings for torrents in tests; `peers` is what this device, helping, starts with.
async fn torrent_node(name: &'static str, peers: Option<Vec<SocketAddr>>) -> Node {
    let mut node = Node::new(name).await;
    let leech = TorrentSession::new(TorrentConfig::local(node.dir.path().join("torrent")))
        .await
        .expect("session");
    node.engine
        .set_torrent_provider(Arc::new(FixedProvider(Arc::new(leech))));
    node.together.shutdown().await;
    let cfg = Config {
        torrent: Some(TorrentConfig::local("")),
        torrent_peers: peers,
        torrent_judge_after: Duration::from_secs(8),
        ..quick(node.dir.path())
    };
    let power = node.power.subscribe();
    node.together = Together::start(
        &node.engine,
        &node.mesh,
        cfg,
        Arc::new(move || *power.borrow()),
    );
    node
}

/// Two paired devices on lines of their own; the second one, helping, uses seeder 1.
async fn two(sw: &Swarm) -> (Node, Node) {
    let pc = torrent_node("pc", None).await;
    let phone = torrent_node("phone", Some(vec![sw.at(1)])).await;
    pc.pair(&phone).await;
    pc.on_line("fibre").await;
    phone.on_line("5g").await;
    (pc, phone)
}

/// A job for the torrent, with seeder 0 as its peer.
fn request(node: &Node, sw: &Swarm, together: bool) -> JobRequest {
    let mut src = Source::torrent_file(&sw.torrent).expect("source");
    if let Source::Torrent { peers, .. } = &mut src {
        peers.push(sw.at(0).to_string());
    }
    let mut r = JobRequest::to_dir(src, node.dir.path().join("out"));
    r.policy.together = together.then(ndm_types::Together::default);
    r
}

async fn finishes(node: &Node, running: Running, sw: &Swarm) {
    match running.task.await.expect("task") {
        JobOutcome::Done(_) => {}
        o => panic!("{o:?}"),
    }
    for (name, content) in &sw.files {
        let got = std::fs::read(node.dir.path().join("out").join(name)).expect("file");
        assert!(got == *content, "{}", name.display());
    }
}

/// Bytes the helper has brought so far.
fn brought(node: &Node, id: JobId) -> u64 {
    let info = node.info(id);
    info.devices
        .iter()
        .filter(|d| !d.this)
        .map(|d| d.bytes)
        .sum()
}

async fn until_brought(node: &Node, running: &Running, bytes: u64) {
    for _ in 0..1200 {
        if brought(node, running.id) >= bytes {
            return;
        }
        assert!(
            !running.task.is_finished(),
            "done before the helper brought {bytes}: {:?}",
            node.info(running.id)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no help: {:?}", node.info(running.id));
}

fn set_helpers(node: &Node, id: JobId, on: bool) {
    let together = on.then(ndm_types::Together::default);
    node.engine.set_helpers(id, together).expect("set");
}

const BIG: &[usize] = &[96];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_brings_data_and_it_is_faster() {
    let _one = ONE.lock().await;
    let sw = swarm(BIG, 2, false).await;
    let (pc, phone) = two(&sw).await;

    let alone = torrent_node("alone", None).await;
    let began = Instant::now();
    let job = alone.start(&request(&alone, &sw, false));
    finishes(&alone, job, &sw).await;
    let alone_took = began.elapsed();
    let before = (sw.uploaded(0).await, sw.uploaded(1).await);

    let began = Instant::now();
    let job = pc.start(&request(&pc, &sw, true));
    let id = job.id;
    finishes(&pc, job, &sw).await;
    let took = began.elapsed();
    let from = (
        sw.uploaded(0).await - before.0,
        sw.uploaded(1).await - before.1,
    );
    let info = pc.info(id);
    eprintln!(
        "96 MiB at 4 MiB/s a line: alone {alone_took:?}, with a helper {took:?}; from outside \
         {} + {} MiB; {info:?}",
        from.0 >> 20,
        from.1 >> 20,
    );
    assert_eq!(info.note, None);
    let [me, other] = info.devices.as_slice() else {
        panic!("{info:?}");
    };
    assert!(me.this && me.name == "pc" && other.name == "phone" && !other.this);
    assert!(other.bytes > 16 * MIB as u64, "{info:?}");
    assert!(from.1 > 16 * MIB as u64, "{from:?}");
    assert!(from.0 < sw.size() - 8 * MIB as u64, "{from:?}");
    phone.is_clean().await;
    let log = phone.mesh.log(20).expect("log");
    let help = log.iter().find(|e| e.action == "help").expect("written");
    assert!(help.allowed && help.device == "pc", "{help:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switched_on_while_running_and_off_again() {
    let _one = ONE.lock().await;
    let sw = swarm(&[128], 2, false).await;
    let (pc, phone) = two(&sw).await;
    let mut job = pc.start(&request(&pc, &sw, false));
    job.reaches(4 * MIB).await;
    assert_eq!(pc.info(job.id), ndm_types::TogetherInfo::default());

    set_helpers(&pc, job.id, true);
    until_brought(&pc, &job, 8 * MIB as u64).await;
    assert_eq!(phone.together.helping(), 1);

    set_helpers(&pc, job.id, false);
    phone.is_clean().await;
    assert!(!job.task.is_finished(), "it went on by itself");
    let id = job.id;
    finishes(&pc, job, &sw).await;
    let info = pc.info(id);
    assert_eq!(info.note, None);
    assert!(brought(&pc, id) >= 8 * MIB as u64, "what it did stays");
    assert!(info.devices.iter().all(|d| d.speed_bps == 0), "{info:?}");
}

/// A helper that finds nobody to fetch from brings nothing: it is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_that_brings_nothing_is_let_go() {
    let _one = ONE.lock().await;
    let sw = swarm(&[160], 1, false).await;
    let pc = torrent_node("pc", None).await;
    let phone = torrent_node("phone", Some(Vec::new())).await;
    pc.pair(&phone).await;
    pc.on_line("fibre").await;
    phone.on_line("5g").await;
    let job = pc.start(&request(&pc, &sw, true));
    let id = job.id;
    for _ in 0..700 {
        if pc.info(id).note.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let note = pc.info(id).note.unwrap_or_default();
    // Which of the two depends on how fast the first seconds alone were.
    let whys = ["did not make it faster", "too slow to help"];
    assert!(whys.iter().any(|w| note.contains(w)), "{note:?}");
    assert!(!job.task.is_finished());
    phone.is_clean().await;
    finishes(&pc, job, &sw).await;
}

/// Two devices on one line would only take speed from each other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_on_the_same_line_does_not_help() {
    let _one = ONE.lock().await;
    let sw = swarm(&[48], 2, false).await;
    let (pc, phone) = two(&sw).await;
    phone.on_line("fibre").await;
    let job = pc.start(&request(&pc, &sw, true));
    let id = job.id;
    finishes(&pc, job, &sw).await;
    let info = pc.info(id);
    let note = info.note.clone().unwrap_or_default();
    assert!(note.contains("share one internet line"), "{info:?}");
    assert!(info.devices.iter().all(|d| d.this), "{info:?}");
    assert_eq!(sw.uploaded(1).await, 0);
    phone.is_clean().await;
}

/// Who helped before stays on record, and why nobody does now is said all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_reason_is_given_also_when_one_helped_before() {
    let _one = ONE.lock().await;
    let sw = swarm(&[128], 2, false).await;
    let (pc, phone) = two(&sw).await;
    let job = pc.start(&request(&pc, &sw, true));
    let id = job.id;
    until_brought(&pc, &job, 8 * MIB as u64).await;
    job.pause.cancel();
    assert!(matches!(job.task.await.expect("task"), JobOutcome::Paused));
    phone.is_clean().await;

    phone.on_line("fibre").await;
    let job = pc.run(id);
    for _ in 0..200 {
        if pc.info(id).note.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let info = pc.info(id);
    let note = info.note.clone().unwrap_or_default();
    assert!(note.contains("share one internet line"), "{info:?}");
    assert!(brought(&pc, id) >= 8 * MIB as u64, "{info:?}");
    assert!(!job.task.is_finished());
    finishes(&pc, job, &sw).await;
    let info = pc.info(id);
    assert_eq!(info.note, None, "it did help with this file: {info:?}");
}

/// A helper that joins late does not fetch what is there already: not from the asking
/// device, and not from outside either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_there_already_is_not_fetched_by_the_helper() {
    let _one = ONE.lock().await;
    let sw = swarm(&[128], 2, false).await;
    let (pc, phone) = two(&sw).await;
    let mut job = pc.start(&request(&pc, &sw, false));
    job.reaches(64 * MIB).await;
    let id = job.id;
    set_helpers(&pc, id, true);
    finishes(&pc, job, &sw).await;
    let receipt = pc.store.get_receipt(id).expect("store").expect("done");
    let given = receipt.torrent.expect("a torrent").uploaded_bytes;
    let outside = sw.uploaded(1).await;
    eprintln!(
        "helper: {} MiB copied, {} MiB from outside, {} MiB brought",
        given >> 20,
        outside >> 20,
        brought(&pc, id) >> 20,
    );
    assert!(brought(&pc, id) > 16 * MIB as u64, "{:?}", pc.info(id));
    assert!(
        given < MIB as u64,
        "it copied {given} from the asking device"
    );
    assert!(outside < 60 * MIB as u64, "it fetched {outside}");
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switched_on_while_paused_then_resumed() {
    let _one = ONE.lock().await;
    let sw = swarm(BIG, 2, false).await;
    let (pc, phone) = two(&sw).await;
    let mut job = pc.start(&request(&pc, &sw, false));
    job.reaches(8 * MIB).await;
    job.pause.cancel();
    let id = job.id;
    assert!(matches!(job.task.await.expect("task"), JobOutcome::Paused));

    set_helpers(&pc, id, true);
    assert_eq!(phone.together.helping(), 0, "only stored");
    let job = pc.run(id);
    finishes(&pc, job, &sw).await;
    assert!(brought(&pc, id) > 8 * MIB as u64, "{:?}", pc.info(id));
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_that_vanishes_is_not_missed() {
    let _one = ONE.lock().await;
    let sw = swarm(BIG, 2, false).await;
    let (pc, phone) = two(&sw).await;
    let job = pc.start(&request(&pc, &sw, true));
    let id = job.id;
    until_brought(&pc, &job, 8 * MIB as u64).await;
    phone.stop().await;
    phone.is_clean().await;
    finishes(&pc, job, &sw).await;
    assert!(brought(&pc, id) >= 8 * MIB as u64, "{:?}", pc.info(id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_removes_everything_when_the_asking_device_vanishes() {
    let _one = ONE.lock().await;
    let sw = swarm(BIG, 2, false).await;
    let (pc, phone) = two(&sw).await;
    let job = pc.start(&request(&pc, &sw, true));
    until_brought(&pc, &job, 4 * MIB as u64).await;
    pc.mesh.shutdown().await;
    phone.is_clean().await;
    job.pause.cancel();
    job.task.await.expect("task");

    // What a run that was cut short left goes at the next start.
    let left = phone.dir.path().join("help/torrents/x");
    std::fs::create_dir_all(&left).expect("dirs");
    phone.together.shutdown().await;
    let _again = Together::start(
        &phone.engine,
        &phone.mesh,
        quick(phone.dir.path()),
        Arc::new(Default::default),
    );
    assert!(!left.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn several_files_of_which_some_are_wanted() {
    let _one = ONE.lock().await;
    let mut sw = swarm(&[40, 30, 48], 2, false).await;
    let (pc, phone) = two(&sw).await;
    let mut r = request(&pc, &sw, true);
    let info = pc.engine.inspect_torrent(&r.source).await.expect("inspect");
    let index = |name: &str| {
        let f = info.files.iter().find(|f| f.path == name);
        f.expect("file").index
    };
    if let Source::Torrent { select, .. } = &mut r.source {
        *select = Some(vec![index("0.bin"), index("2.bin")]);
    }
    let (skipped, _) = sw.files.remove(1);
    let job = pc.start(&r);
    let id = job.id;
    finishes(&pc, job, &sw).await;
    assert!(brought(&pc, id) > 16 * MIB as u64, "{:?}", pc.info(id));
    // Pieces at the edges may have touched it, the whole of it never.
    let there = std::fs::read(pc.dir.path().join("out").join(skipped)).unwrap_or_default();
    assert!(there != data(30 * MIB + 1001).to_vec());
    let total: u64 = pc.info(id).devices.iter().map(|d| d.bytes).sum();
    assert!(total <= sw.size(), "{total} of {}", sw.size());
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn private_and_small_torrents_stay_here_and_say_why() {
    let _one = ONE.lock().await;
    let private = swarm(&[12], 2, true).await;
    let small = swarm(&[6], 2, false).await;
    for (sw, says) in [(&private, "private"), (&small, "little of the torrent")] {
        let (pc, phone) = two(sw).await;
        let job = pc.start(&request(&pc, sw, true));
        let id = job.id;
        finishes(&pc, job, sw).await;
        let info = pc.info(id);
        let note = info.note.clone().unwrap_or_default();
        assert!(
            note.starts_with("Only this device: ") && note.contains(says),
            "{info:?}"
        );
        assert!(info.devices.is_empty(), "{info:?}");
        assert_eq!(sw.uploaded(1).await, 0);
        assert_eq!(phone.together.helping(), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_was_not_asked_gets_no_connection() {
    let _one = ONE.lock().await;
    let sw = swarm(BIG, 2, false).await;
    let (pc, phone) = two(&sw).await;
    let laptop = torrent_node("laptop", None).await;
    pc.pair(&laptop).await;
    let pc_id = pc.mesh.this_device().expect("id");
    let phone_id = phone.mesh.this_device().expect("id").to_string();
    let mut r = request(&pc, &sw, false);
    r.policy.together = Some(ndm_types::Together {
        devices: Some(vec![phone_id]),
    });
    let job = pc.start(&r);
    until_brought(&pc, &job, 4 * MIB as u64).await;

    let mut ch = laptop
        .mesh
        .open_channel(pc_id, "swarm/1/torrent-peer")
        .await
        .expect("a member can open a channel");
    let hello = format!("{{\"info_hash\":\"{}\"}}", sw.hash);
    ch.send(hello.as_bytes()).await.expect("send");
    // A BitTorrent handshake, which the torrent would answer.
    let mut handshake = b"\x13BitTorrent protocol\0\0\0\0\0\0\0\0".to_vec();
    handshake.extend(hex::decode(&sw.hash).expect("hex"));
    handshake.extend([7; 20]);
    let _ = ch.send(&handshake).await;
    let answer = tokio::time::timeout(Duration::from_secs(10), ch.recv()).await;
    assert!(
        matches!(answer, Ok(Ok(None) | Err(_))),
        "it got an answer: {answer:?}"
    );
    finishes(&pc, job, &sw).await;
}
