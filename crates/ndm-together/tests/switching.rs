//! "Use all my devices" and "Only this device" for a download that has begun, while it runs
//! and while it is paused (`docs/torrent-together.md`).
#![allow(missing_docs, clippy::expect_used)]

mod common;

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use common::server::Server;
use common::*;
use ndm_engine::JobOutcome;
use ndm_engine::together::{TogetherEnd, TogetherJob};
use ndm_types::{Digest, HashAlgo, JobId, JobRequest, JobState, Together};
use url::Url;

/// These tests depend on speeds: one at a time.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Two paired devices on lines of their own.
async fn two() -> (Node, Node) {
    let (pc, phone) = (Node::new("pc").await, Node::new("phone").await);
    pc.pair(&phone).await;
    pc.on_line("fibre").await;
    phone.on_line("5g").await;
    (pc, phone)
}

/// A request that begins alone. Few connections: fewer pieces are there only in part.
fn alone(pc: &Node, url: &Url) -> JobRequest {
    let mut r = pc.request(url);
    r.policy.together = None;
    r.policy.connections = 2;
    r.policy.hash = Some(false);
    r
}

fn choose(pc: &Node, id: JobId, on: bool) {
    let choice = on.then(Together::default);
    pc.engine.set_helpers(id, choice).expect("switch");
}

/// The bytes the segments say are there.
fn done_in(pc: &Node, id: JobId) -> Vec<Range<u64>> {
    let segments = pc.store.load_segments(id).expect("segments");
    segments
        .iter()
        .filter(|s| s.done > 0)
        .map(|s| s.start..s.start + s.done)
        .collect()
}

fn size(r: &[Range<u64>]) -> u64 {
    r.iter().map(|r| r.end - r.start).sum()
}

/// From now on, note whether the job ever shows as anything but working.
fn watch_states(pc: &Node, id: JobId) -> Arc<AtomicBool> {
    let stopped = Arc::new(AtomicBool::new(false));
    let (store, seen) = (pc.store.clone(), Arc::clone(&stopped));
    tokio::spawn(async move {
        loop {
            match store.get_job(id).map(|j| j.state) {
                Ok(JobState::Paused | JobState::Failed(_) | JobState::Queued) => {
                    seen.store(true, Ordering::Relaxed);
                }
                Ok(JobState::Done) | Err(_) => break,
                Ok(_) => {}
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    stopped
}

/// Who helped, and that hardly anything was fetched twice.
fn helped_and_kept(pc: &Node, s: &Server, id: JobId) {
    let info = pc.info(id);
    assert_eq!(info.note, None);
    assert!(
        info.devices.iter().any(|d| !d.this && d.bytes > 0),
        "{info:?}"
    );
    assert!(sent(s)["phone"] > 0);
    // At the switch a third was there; fetched again it would show here.
    assert!(total(s) < 1.2, "{}", total(s));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switched_on_while_it_runs() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(96, &[("pc", 8), ("phone", 8)]).await;
    let mut job = pc.start(&alone(&pc, &url));
    let id = job.id;
    job.reaches(32 * MIB).await;
    let stopped = watch_states(&pc, id);
    choose(&pc, id, true);
    // The same choice again changes nothing.
    choose(&pc, id, true);
    job.done(&s).await;
    assert!(!stopped.load(Ordering::Relaxed), "it showed as stopped");
    helped_and_kept(&pc, &s, id);
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switched_on_while_it_is_paused() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(96, &[("pc", 8), ("phone", 8)]).await;
    let mut job = pc.start(&alone(&pc, &url));
    let id = job.id;
    job.reaches(32 * MIB).await;
    job.pause.cancel();
    assert_eq!(job.task.await.expect("task"), JobOutcome::Paused);
    assert!(size(&done_in(&pc, id)) >= 32 * MIB as u64);
    choose(&pc, id, true);
    pc.run(id).done(&s).await;
    helped_and_kept(&pc, &s, id);
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switched_off_while_it_runs() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(96, &[("pc", 8), ("phone", 8)]).await;
    let mut req = alone(&pc, &url);
    req.policy.together = Some(Together::default());
    let mut job = pc.start(&req);
    let id = job.id;
    job.reaches(40 * MIB).await;
    assert!(sent(&s).contains_key("phone"), "it helps: {:?}", sent(&s));
    let stopped = watch_states(&pc, id);
    choose(&pc, id, false);
    phone.is_clean().await;
    let theirs = sent(&s)["phone"];
    job.done(&s).await;
    assert!(!stopped.load(Ordering::Relaxed), "it showed as stopped");
    assert_eq!(sent(&s)["phone"], theirs, "it was let go");
    assert_eq!(pc.info(id).note, None);
    // Pieces on their way at the switch are fetched again.
    assert!(total(&s) < 1.3, "{}", total(&s));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switched_back_and_forth() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(96, &[("pc", 8), ("phone", 8)]).await;
    let mut job = pc.start(&alone(&pc, &url));
    let id = job.id;
    job.reaches(16 * MIB).await;
    let stopped = watch_states(&pc, id);
    for on in [true, false, true, false, true] {
        choose(&pc, id, on);
    }
    job.reaches(56 * MIB).await;
    choose(&pc, id, false);
    tokio::time::sleep(Duration::from_millis(30)).await;
    choose(&pc, id, true);
    let only_phone = Together {
        devices: Some(vec![phone.mesh.this_device().expect("id").to_string()]),
    };
    pc.engine.set_helpers(id, Some(only_phone)).expect("switch");
    job.done(&s).await;
    assert!(!stopped.load(Ordering::Relaxed), "it showed as stopped");
    assert!(total(&s) < 1.35, "{}", total(&s));
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_right_after_a_switch_counts() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(96, &[("pc", 8), ("phone", 8)]).await;
    let mut job = pc.start(&alone(&pc, &url));
    let id = job.id;
    for (on, at) in [(true, 24), (false, 48)] {
        job.reaches(at * MIB).await;
        choose(&pc, id, on);
        job.pause.cancel();
        assert_eq!(job.task.await.expect("task"), JobOutcome::Paused);
        assert_eq!(pc.store.get_job(id).expect("job").state, JobState::Paused);
        assert!(size(&done_in(&pc, id)) >= at as u64 * MIB as u64);
        choose(&pc, id, !on);
        job = pc.run(id);
    }
    job.done(&s).await;
    assert!(total(&s) < 1.35, "{}", total(&s));
    phone.is_clean().await;
}

/// Begin alone, pause, damage a byte that is there, and go on with the others.
async fn damaged(expect: bool) -> (Node, Arc<Server>, JobOutcome) {
    let (pc, _phone) = two().await;
    let (s, url) = source(40, &[("pc", 8), ("phone", 8)]).await;
    let mut req = alone(&pc, &url);
    req.policy.hash = Some(true);
    req.expect = expect.then(|| {
        let hex = blake3::hash(&s.data).to_hex();
        Digest::new(HashAlgo::Blake3, &hex).expect("digest")
    });
    let mut job = pc.start(&req);
    let id = job.id;
    job.reaches(16 * MIB).await;
    job.pause.cancel();
    assert_eq!(job.task.await.expect("task"), JobOutcome::Paused);
    let part = pc
        .store
        .get_job(id)
        .expect("job")
        .resolved
        .expect("resolved");
    let at = done_in(&pc, id)[0].start + 100;
    let mut bytes = std::fs::read(&part.part_path).expect("part");
    bytes[at as usize] ^= 1;
    std::fs::write(&part.part_path, bytes).expect("damage");
    choose(&pc, id, true);
    let end = pc.run(id).task.await.expect("task");
    (pc, s, end)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_damaged_part_does_not_pass_as_checked() {
    let _one = ONE.lock().await;
    // With a checksum it is noticed, and fetched once more.
    let (_pc, s, end) = damaged(true).await;
    let JobOutcome::Done(r) = end else {
        panic!("{end:?}");
    };
    assert!(std::fs::read(&r.path).expect("file") == s.data);
    // Without one, the receipt is about the file that is there.
    let (_pc, s, end) = damaged(false).await;
    let JobOutcome::Done(r) = end else {
        panic!("{end:?}");
    };
    let file = std::fs::read(&r.path).expect("file");
    assert!(file != s.data);
    assert_eq!(r.blake3, blake3::hash(&file).to_hex().to_string());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_cannot_be_shared_goes_on_and_says_why() {
    let _one = ONE.lock().await;
    let (pc, _phone) = two().await;
    let lonely = Node::new("pc").await;
    let mut no_ranges = Server::new(data(12 * MIB));
    no_ranges.no_ranges = true;
    no_ranges
        .lines
        .insert("pc".into(), ndm_swarm::Throttle::new(4 * MIB as u64));
    let cases = [
        (&pc, source(3, &[("pc", 1)]).await, "the file is small"),
        (&pc, no_ranges.start().await, "cannot send parts"),
        (&lonely, source(24, &[("pc", 8)]).await, "no other device"),
    ];
    for (node, (s, url), says) in cases {
        let mut job = node.start(&alone(node, &url));
        let id = job.id;
        job.reaches(s.data.len() / 3).await;
        choose(node, id, true);
        job.done(&s).await;
        let note = node.info(id).note.unwrap_or_default();
        assert!(
            note.starts_with("Only this device: ") && note.contains(says),
            "{says}: {note:?}"
        );
        assert!(total(&s) < 1.15, "{says}: {}", total(&s));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switched_on_before_the_server_has_answered() {
    let _one = ONE.lock().await;
    let (pc, _phone) = two().await;
    let mut s = Server::new(data(96 * MIB));
    s.delay = Duration::from_millis(800);
    for line in ["pc", "phone"] {
        let speed = ndm_swarm::Throttle::new(8 * MIB as u64);
        s.lines.insert(line.into(), speed);
    }
    let (s, url) = s.start().await;
    let job = pc.start(&alone(&pc, &url));
    let id = job.id;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(sent(&s).is_empty());
    choose(&pc, id, true);
    job.done(&s).await;
    assert!(sent(&s)["phone"] > 0, "{:?}", pc.info(id));
}

/// As after a failure or a killed process: nothing says what the others' help brought but
/// the journal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switched_off_after_it_broke_off() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(96, &[("pc", 8), ("phone", 8)]).await;
    let mut req = alone(&pc, &url);
    req.policy.together = Some(Together::default());
    let mut job = pc.start(&req);
    let id = job.id;
    job.reaches(48 * MIB).await;
    job.task.abort();
    assert!(job.task.await.is_err());
    assert!(size(&done_in(&pc, id)) < 8 * MIB as u64);
    choose(&pc, id, false);
    pc.run(id).done(&s).await;
    // Pieces on their way then are fetched again, and the other device is not told to
    // stop at once: it fetches a little for nothing.
    assert!(sent(&s)["pc"] < s.data.len() as u64, "{:?}", sent(&s));
    assert!(
        total(&s) < 1.4,
        "{} {:?}",
        total(&s),
        phone.together.helping()
    );
}

/// Gives the download back at once, and says nothing is there.
struct Forgets;

#[async_trait]
impl ndm_engine::together::Together for Forgets {
    async fn download(&self, job: TogetherJob) -> TogetherEnd {
        assert!(!job.have.is_empty());
        job.stop.cancelled().await;
        TogetherEnd::Paused(Vec::new())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_was_handed_over_is_not_lost() {
    let _one = ONE.lock().await;
    let pc = Node::new("pc").await;
    pc.engine.set_together(Some(Arc::new(Forgets)));
    let (s, url) = source(24, &[("pc", 8)]).await;
    let mut job = pc.start(&alone(&pc, &url));
    let id = job.id;
    job.reaches(8 * MIB).await;
    job.pause.cancel();
    assert_eq!(job.task.await.expect("task"), JobOutcome::Paused);
    let before = size(&done_in(&pc, id));
    choose(&pc, id, true);
    let job = pc.run(id);
    tokio::time::sleep(Duration::from_millis(500)).await;
    job.pause.cancel();
    assert_eq!(job.task.await.expect("task"), JobOutcome::Paused);
    assert_eq!(size(&done_in(&pc, id)), before);
    choose(&pc, id, false);
    pc.run(id).done(&s).await;
    assert!(total(&s) < 1.1, "{}", total(&s));
}
