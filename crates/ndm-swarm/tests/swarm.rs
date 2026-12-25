//! Whole swarms in simulated time: real files, real hashes, lines and links with a
//! given speed. Nothing here touches the network.
#![allow(clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use ndm_swarm::message::{AbortReason, Message, SignedPiece, Status, WebState};
use ndm_swarm::*;
use sha2::{Digest, Sha256};
use tokio::time::Instant;

/// 8 MiB in 128 pieces; the last one is short.
const SIZE: u64 = 8 * MIB - 1000;

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().expect("tmp")
}

/// Time a single device needs.
async fn alone(speed: u64) -> Duration {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let d = vec![Device::new(0, &origin, 0, &Throttle::new(speed), true)];
    let start = Instant::now();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    let report = net.devices[0].result().await.expect("report");
    check_file(&net.devices[0], &origin);
    // What was under way when a second connection took over the rest of a piece.
    assert!(origin.sent() - SIZE < 2 * PIECE);
    assert_eq!(report.by_device()[&key(0).id()].len(), 128);
    let root = blake3::hash(&origin.data).to_hex().to_string();
    assert_eq!(report.blake3, Some(root));
    start.elapsed()
}

#[tokio::test(start_paused = true)]
async fn two_lanes_are_faster_than_one() {
    let single = alone(MIB).await;
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let d = vec![
        Device::new(0, &origin, 0, &Throttle::new(MIB), true),
        Device::new(1, &origin, 1, &Throttle::new(MIB / 2), false),
    ];
    let start = Instant::now();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    let report = net.devices[0].result().await.expect("report");
    let gain = single.as_secs_f64() / start.elapsed().as_secs_f64();
    assert!(gain > 1.35, "gain {gain}");
    check_file(&net.devices[0], &origin);

    // Who fetched what is on record, and the faster line did more.
    let by = report.by_device();
    let (mine, theirs) = (by[&key(0).id()].len(), by[&key(1).id()].len());
    assert_eq!(mine + theirs, 128);
    assert!(mine > theirs && theirs > 30, "{mine} and {theirs}");
    assert!(
        origin.sent() < SIZE + 8 * PIECE,
        "{} extra",
        origin.sent() - SIZE
    );

    let helper = net.devices[1].result().await.expect("helper");
    assert!(helper.complete && helper.blake3.is_none());
    check_clean(&net.devices[1]);
}

#[tokio::test(start_paused = true)]
async fn one_lane_is_no_slower_and_wastes_nothing() {
    let single = alone(MIB).await;
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let line = Throttle::new(MIB);
    let d = (0..3)
        .map(|i| Device::new(i, &origin, 0, &line, i == 1))
        .collect::<Vec<_>>();
    let start = Instant::now();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    let report = net.devices[1].result().await.expect("report");
    let took = start.elapsed();
    assert!(took < single.mul_f64(1.05), "{took:?}, alone {single:?}");
    // What was under way when a second connection took over the rest of a piece.
    assert!(origin.sent() - SIZE < 2 * PIECE);
    assert_eq!(report.by_device().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn five_devices_two_targets_three_lanes() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let lines = [MIB, MIB / 2, MIB / 4].map(Throttle::new);
    let d: Vec<_> = (0..5)
        .map(|i| {
            let lane = i % 3;
            Device::new(i, &origin, lane as u8, &lines[lane], i == 0 || i == 4).seed(
                &origin,
                &lines[lane],
                |s| s.breaks = Some(7),
            )
        })
        .collect();
    let digest = ExpectedDigest::Sha256(Sha256::digest(&origin.data).into());
    let mut net = Net::start(dir.path(), manifest(&origin, &d, Some(digest)), d).await;
    let mut origins = BTreeSet::new();
    for d in &mut net.devices {
        let r = d.result().await.expect("report");
        assert!(r.complete && r.flagged.is_empty(), "{:?}", r.flagged);
        origins.extend(r.by_device().into_keys());
    }
    for i in [0, 4] {
        check_file(&net.devices[i], &origin);
    }
    for i in [1, 2, 3] {
        check_clean(&net.devices[i]);
    }
    assert!(origins.len() >= 3, "only {} devices fetched", origins.len());
}

#[tokio::test(start_paused = true)]
async fn a_device_that_vanishes_is_replaced() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let d = (0..3)
        .map(|i| Device::new(i, &origin, i as u8, &Throttle::new(MIB), i == 0))
        .collect::<Vec<_>>();
    let start = Instant::now();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    net.devices[0].held(SIZE / 3).await;
    net.devices[1].vanish();
    let report = net.devices[0].result().await.expect("report");
    check_file(&net.devices[0], &origin);
    // A third at triple speed, the rest at double speed: 0.9 + 2.7 s, and no pause.
    let took = start.elapsed();
    assert!(took < Duration::from_millis(4200), "{took:?}");
    assert!(report.flagged.is_empty());
    assert!(net.devices[1].result_after_abort().await);
    check_clean(&net.devices[1]);
}

#[tokio::test(start_paused = true)]
async fn a_corrupting_device_is_excluded() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let mut d = (0..3)
        .map(|i| Device::new(i, &origin, i as u8, &Throttle::new(MIB), i == 0))
        .collect::<Vec<_>>();
    d[1].corrupts = true;
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    let report = net.devices[0].result().await.expect("report");
    check_file(&net.devices[0], &origin);
    let bad = Flagged {
        device: key(1).id(),
        reason: Flag::BadPiece,
    };
    assert_eq!(report.flagged, [bad]);
    assert!(report.stats.discarded > 0);
    // Nothing it sent is in the file.
    assert!(!report.by_device().contains_key(&key(1).id()));
}

/// A device that signs for data the source never had. Only the digest can tell.
#[tokio::test(start_paused = true)]
async fn a_lie_does_not_survive_the_digest() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let line = Throttle::new(MIB);
    let d = vec![
        Device::new(0, &origin, 0, &line, true),
        Device::new(1, &origin, 1, &line, false).seed(&origin, &line, |s| s.lies = true),
    ];
    let digest = ExpectedDigest::Blake3(*blake3::hash(&origin.data).as_bytes());
    let mut net = Net::start(dir.path(), manifest(&origin, &d, Some(digest)), d).await;
    let e = net.devices[0].result().await.expect_err("mismatch");
    assert!(matches!(e, SwarmError::DigestMismatch { .. }), "{e}");
    assert!(!net.devices[0].part.exists());
}

#[tokio::test(start_paused = true)]
async fn a_refused_device_still_gets_and_passes_on() {
    // 0 and 1 want the file and are refused; 2 can fetch, but uploads slowly.
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let line = Throttle::new(MIB);
    let mut d = vec![
        Device::new(0, &origin, 0, &line, true).seed(&origin, &line, |s| s.refused = true),
        Device::new(1, &origin, 1, &line, true).seed(&origin, &line, |s| s.refused = true),
        Device::new(2, &origin, 2, &line, false),
    ];
    d[2].up = Throttle::new(MIB);
    let start = Instant::now();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    let mut passed_on = 0;
    for d in &mut net.devices[..2] {
        let r = d.result().await.expect("report");
        check_file(d, &origin);
        assert_eq!(r.by_device().len(), 1);
        passed_on += r.stats.sent;
    }
    assert!(passed_on > SIZE / 2, "{passed_on}");
    // Sent twice, 16 MiB would take the slow upload 16 s.
    let took = start.elapsed();
    assert!(took < Duration::from_secs(13), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn nobody_can_fetch() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let line = Throttle::new(MIB);
    let d = (0..2)
        .map(|i| {
            Device::new(i, &origin, i as u8, &line, i == 0)
                .seed(&origin, &line, |s| s.refused = true)
        })
        .collect::<Vec<_>>();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    let e = net.devices[0].result().await.expect_err("no source");
    assert_eq!(e, SwarmError::NoSource("HTTP 403".into()));
    net.devices[1].result().await.expect("helper leaves");
    check_clean(&net.devices[1]);
}

#[tokio::test(start_paused = true)]
async fn another_version_ends_the_swarm_for_all() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let d = (0..4)
        .map(|i| Device::new(i, &origin, i as u8, &Throttle::new(MIB), i < 2))
        .collect::<Vec<_>>();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    net.devices[0].held(SIZE / 3).await;
    origin.change();
    for r in &mut net.devices {
        assert_eq!(r.result().await, Err(SwarmError::SourceChanged));
        assert!(!r.part.exists() && saved_manifest(&r.part, &key(0)).is_none());
        check_clean(r);
    }
}

#[tokio::test(start_paused = true)]
async fn a_target_restarts_and_goes_on() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let lines = [MIB, MIB / 2].map(Throttle::new);
    let d = vec![
        Device::new(0, &origin, 0, &lines[0], true),
        Device::new(1, &origin, 1, &lines[1], false),
    ];
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    net.devices[0].held(SIZE / 2).await;
    net.devices[0].vanish();
    assert!(net.devices[0].result_after_abort().await);
    let before = origin.sent();
    tokio::time::sleep(Duration::from_secs(3)).await;

    // The helper is still there. The manifest is found beside the file.
    let part = net.devices[0].part.clone();
    let saved = saved_manifest(&part, &key(0)).expect("saved");
    assert_eq!(saved.id(), net.manifest.id());
    net.devices[0] = spawn(
        dir.path(),
        &saved,
        Device::new(0, &origin, 0, &lines[0], true),
    );
    net.connect(0, 1).await;
    net.devices[0].held(1).await;
    assert!(net.devices[0].progress.borrow().held >= SIZE / 2);
    let report = net.devices[0].result().await.expect("report");
    check_file(&net.devices[0], &origin);
    assert!(origin.sent() - before < SIZE / 2 + 12 * PIECE);
    assert!(origin.sent() < SIZE + 16 * PIECE, "{}", origin.sent());
    // Pieces from before the restart keep their origin.
    let by = report.by_device();
    assert!(by[&key(1).id()].len() > 20, "{}", by[&key(1).id()].len());
    net.devices[1].result().await.expect("helper");
    check_clean(&net.devices[1]);
}

#[tokio::test(start_paused = true)]
async fn cancelling_keeps_the_part_and_cleans_helpers() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let d = (0..2)
        .map(|i| Device::new(i, &origin, i as u8, &Throttle::new(MIB), i == 0))
        .collect::<Vec<_>>();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    net.devices[0].held(SIZE / 4).await;
    for r in &mut net.devices {
        r.cancel.cancel();
        assert_eq!(r.result().await, Err(SwarmError::Cancelled));
    }
    assert!(saved_manifest(&net.devices[0].part, &key(0)).is_some());
    check_clean(&net.devices[1]);
}

#[tokio::test(start_paused = true)]
async fn metered_devices_stay_out_until_that_changes() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let mut d = (0..2)
        .map(|i| Device::new(i, &origin, i as u8, &Throttle::new(MIB), i == 0))
        .collect::<Vec<_>>();
    d[1].power.send_replace(Power {
        metered: true,
        low_battery: false,
    });
    let power = d[1].power.clone();
    d[1].options.status_interval = Duration::from_millis(500);
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    net.devices[0].held(SIZE / 2).await;
    assert_eq!(net.devices[0].progress.borrow().from_devices, 0);
    power.send_replace(Power::default());
    let r = net.devices[0].result().await.expect("report");
    check_file(&net.devices[0], &origin);
    assert!(r.by_device()[&key(1).id()].len() > 16);
}

#[tokio::test(start_paused = true)]
async fn low_on_battery_a_target_fetches_but_a_helper_does_not() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let d = (0..2)
        .map(|i| Device::new(i, &origin, i as u8, &Throttle::new(MIB), i == 0))
        .collect::<Vec<_>>();
    for d in &d {
        d.power.send_replace(Power {
            metered: false,
            low_battery: true,
        });
    }
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    let r = net.devices[0].result().await.expect("report");
    assert_eq!(r.by_device()[&key(0).id()].len(), 128);
}

/// A complete target that waits for a slower one can be stopped without harm.
#[tokio::test(start_paused = true)]
async fn stopping_after_completion_is_no_failure() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let line = Throttle::new(8 * MIB);
    let mut d = vec![
        Device::new(0, &origin, 0, &line, true),
        Device::new(1, &origin, 1, &line, true).seed(&origin, &line, |s| s.refused = true),
    ];
    d[0].up = Throttle::new(MIB / 4);
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    let t = &mut net.devices[0];
    t.progress.wait_for(|p| p.complete).await.expect("progress");
    assert!(!t.task.is_finished(), "the other one still needs it");
    t.cancel.cancel();
    assert!(t.result().await.expect("report").complete);
    check_file(&net.devices[0], &origin);
}

#[tokio::test(start_paused = true)]
async fn speed_limits_are_kept() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let mut d = vec![Device::new(0, &origin, 0, &Throttle::unlimited(), true)];
    d[0].policy.max_fetch = Some(2 * MIB);
    let start = Instant::now();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    net.devices[0].result().await.expect("report");
    let took = start.elapsed();
    assert!(took > Duration::from_millis(3900), "{took:?}");
    assert!(took < Duration::from_millis(4500), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn a_device_that_may_not_help_does_not() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let line = Throttle::new(MIB);
    let target = Device::new(0, &origin, 0, &line, true);
    let mut helper = Device::new(1, &origin, 1, &line, false);
    helper.policy.never_use = true;
    let d = vec![target, helper];
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    let e = net.devices[1].result().await.expect_err("not allowed");
    assert!(matches!(e, SwarmError::NotAllowed(_)));
    net.devices[0].result().await.expect("report");
}

/// The source gives each connection little: none of them may be idle between two pieces,
/// and the end must not wait for single connections.
#[tokio::test(start_paused = true)]
async fn all_connections_work_until_the_end() {
    let (dir, origin) = (tmp(), Origin::new(35 * MIB));
    let line = Throttle::unlimited();
    let mut d =
        Device::new(0, &origin, 0, &line, true).seed(&origin, &line, |s| s.each = Some(2 * MIB));
    d.options.sched.web_slots = 8;
    let me = key(0);
    let m = Manifest::new(origin.source(), MIB, None, vec![me.id()], me.id())
        .and_then(|m| m.sign(&me))
        .expect("manifest");
    let start = Instant::now();
    let mut net = Net::start(dir.path(), m, vec![d]).await;
    net.devices[0].result().await.expect("report");
    check_file(&net.devices[0], &origin);
    // 35 MiB at 8 x 2 MiB/s take 2.19 s. Three pieces for the last round would make it
    // 2.5 s, and 20 ms of waiting for the source before each piece 0.1 s more.
    let took = start.elapsed();
    assert!(took < Duration::from_millis(2400), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn a_pause_loses_no_part_of_a_piece() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let line = Throttle::new(MIB / 8);
    let make = || {
        let mut d = Device::new(0, &origin, 0, &line, true);
        d.options.sched.web_slots = 8;
        d
    };
    let d = vec![make()];
    let m = manifest(&origin, &d, None);
    let mut net = Net::start(dir.path(), m.clone(), d).await;
    // 2 s: 256 KiB over 8 pieces, none of them complete or just a few.
    tokio::time::sleep(Duration::from_secs(2)).await;
    net.devices[0].cancel.cancel();
    let e = net.devices[0].result().await;
    assert_eq!(e, Err(SwarmError::Cancelled));
    let before = origin.sent();
    assert!(before > 200_000, "{before}");
    let mut again = Net::start(dir.path(), m, vec![make()]).await;
    again.devices[0].held(3 * MIB).await;
    again.devices[0].cancel.cancel();
    let _ = again.devices[0].result().await;
    // The rest without a swarm, as the ordinary engine would do it.
    let part = again.devices[0].part.clone();
    let have = salvage(&part);
    let there: u64 = have.iter().map(|r| r.end - r.start).sum();
    assert!(
        origin.sent() - there < 200_000,
        "{} lost",
        origin.sent() - there
    );
    let file = std::fs::read(&part).expect("part");
    for r in have {
        let r = r.start as usize..r.end as usize;
        assert!(file[r.clone()] == origin.data[r], "wrong bytes");
    }
}

#[tokio::test(start_paused = true)]
async fn a_device_can_be_left_out() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let d = (0..2)
        .map(|i| Device::new(i, &origin, i as u8, &Throttle::new(MIB), i == 0))
        .collect::<Vec<_>>();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    net.devices[0].held(SIZE / 4).await;
    let _ = net.devices[0].leave_out.send(key(1).id()).await;
    let report = net.devices[0].result().await.expect("report");
    check_file(&net.devices[0], &origin);
    let theirs = report.by_device()[&key(1).id()].len();
    assert!((1..40).contains(&theirs), "{theirs} pieces");
    assert!(report.flagged.is_empty(), "it did nothing wrong");
}

/// A helper that is given another file than the target is not a changed file.
#[tokio::test(start_paused = true)]
async fn a_helper_that_sees_another_file_only_stops_fetching() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let line = Throttle::new(MIB);
    let other = Origin::new(SIZE);
    other.change();
    let d = vec![
        Device::new(0, &origin, 0, &line, true),
        Device::new(1, &other, 1, &line, false),
    ];
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    let r = net.devices[0].result().await.expect("report");
    assert_eq!(r.by_device().len(), 1);
    check_file(&net.devices[0], &origin);
}

/// A device under the test's own control, connected to a target.
struct Puppet {
    link: mem::MemLink,
    key: mem::Keys,
    swarm: SwarmId,
}

impl Puppet {
    async fn connect(net: &mut Net, i: usize) -> Self {
        let key = key(i);
        let (theirs, link, _) = mem::pair(net.devices[0].id, key.id(), &mem::LinkSpec::default());
        let _ = net.devices[0].links.send(Arc::new(theirs)).await;
        Self {
            link,
            key,
            swarm: net.manifest.id(),
        }
    }

    async fn say(&self, m: &Message) {
        let _ = self.link.send(Channel::Control, m.encode()).await;
    }

    async fn greet(&self, web: WebState) {
        self.say(&Message::Status(Status {
            swarm: self.swarm,
            web,
            serve: true,
            lane: None,
            speed: 0,
            capacity: 0,
            linked: vec![],
        }))
        .await;
    }

    /// Listen until the target says something of interest.
    async fn hear<T>(&self, mut f: impl FnMut(Message) -> Option<T>) -> T {
        loop {
            let frame = self.link.recv().await.expect("link");
            if let Some(t) = f(Message::decode(frame).expect("message")) {
                return t;
            }
        }
    }
}

async fn single(dir: &tempfile::TempDir, origin: &Origin) -> Net {
    let d = vec![Device::new(0, origin, 0, &Throttle::new(MIB), true)];
    Net::start(dir.path(), manifest(origin, &d, None), d).await
}

#[tokio::test(start_paused = true)]
async fn a_wrong_hash_is_noticed_when_the_source_says_otherwise() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let mut net = single(&dir, &origin).await;
    let p = Puppet::connect(&mut net, 1).await;
    p.greet(WebState::Refused).await;
    let real = p
        .hear(|m| match m {
            Message::Have(h) => Some(h[0]),
            _ => None,
        })
        .await;
    let lie = SignedPiece::sign(&p.key, &p.swarm, real.piece, PieceHash([1; 32]));
    p.say(&Message::Have(vec![lie.expect("sign")])).await;
    let report = net.devices[0].result().await.expect("report");
    check_file(&net.devices[0], &origin);
    assert_eq!(report.flagged.len(), 1);
    assert_eq!(report.flagged[0].reason, Flag::BadHash);
}

#[tokio::test(start_paused = true)]
async fn a_helpers_word_that_the_file_changed_loses_nothing() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let mut net = single(&dir, &origin).await;
    let p = Puppet::connect(&mut net, 1).await;
    p.greet(WebState::Refused).await;
    net.devices[0].held(SIZE / 3).await;
    p.say(&Message::Abort(AbortReason::SourceChanged)).await;
    net.devices[0].result().await.expect("goes on");
    check_file(&net.devices[0], &origin);
}

#[tokio::test(start_paused = true)]
async fn nonsense_and_forgeries_exclude_the_sender() {
    let forged = |p: &Puppet| {
        let mut h = SignedPiece::sign(&p.key, &p.swarm, 0, PieceHash([1; 32])).expect("sign");
        h.piece = 1;
        Message::Have(vec![h]).encode()
    };
    let early = |_: &Puppet| Message::Request { id: 0, piece: 0 }.encode();
    let far = |_: &Puppet| Message::Request { id: 0, piece: 128 }.encode();
    let garbage = |_: &Puppet| bytes::Bytes::from_static(b"\x01\xffhello");
    type Say = Box<dyn Fn(&Puppet) -> bytes::Bytes>;
    let cases: [(bool, Say); 4] = [
        (true, Box::new(forged)),
        (false, Box::new(early)),
        (true, Box::new(far)),
        (true, Box::new(garbage)),
    ];
    for (greet, say) in cases {
        let (dir, origin) = (tmp(), Origin::new(SIZE));
        let mut net = single(&dir, &origin).await;
        let p = Puppet::connect(&mut net, 1).await;
        if greet {
            p.greet(WebState::Refused).await;
        }
        let _ = p.link.send(Channel::Control, say(&p)).await;
        let report = net.devices[0].result().await.expect("report");
        check_file(&net.devices[0], &origin);
        assert_eq!(report.flagged[0].reason, Flag::Protocol);
    }
}

#[tokio::test(start_paused = true)]
async fn a_device_that_promises_and_never_delivers_costs_little() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let mut net = single(&dir, &origin).await;
    let p = Puppet::connect(&mut net, 1).await;
    p.greet(WebState::Refused).await;
    // It vouches for a piece it will not send.
    let r = 100 * PIECE as usize..101 * PIECE as usize;
    let hash = net.manifest.manifest().grid().hash(100, &origin.data[r]);
    let h = SignedPiece::sign(&p.key, &p.swarm, 100, hash).expect("sign");
    p.say(&Message::Have(vec![h])).await;
    let start = Instant::now();
    let silent = async {
        loop {
            p.greet(WebState::Refused).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let report = tokio::select! {
        r = net.devices[0].result() => r.expect("report"),
        () = silent => unreachable!(),
    };
    check_file(&net.devices[0], &origin);
    assert!(report.flagged.is_empty());
    let took = start.elapsed();
    assert!(took < Duration::from_secs(45), "{took:?}");
}

/// The target is done and gone, but the news is still on its way when the helper finds
/// that it cannot send any more.
#[tokio::test(start_paused = true)]
async fn the_last_word_of_a_leaving_device_is_heard() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let line = Throttle::new(MIB);
    let (target, helper) = (key(0), Device::new(1, &origin, 1, &line, false));
    let targets = [Device::new(0, &origin, 0, &line, true)];
    let mut net = Net::start(dir.path(), manifest(&origin, &targets, None), vec![helper]).await;
    let spec = mem::LinkSpec {
        latency: Duration::from_secs(5),
        ..mem::LinkSpec::default()
    };
    let (link, theirs, _) = mem::pair(target.id(), key(1).id(), &spec);
    let _ = net.devices[0].links.send(Arc::new(theirs)).await;
    let swarm = net.manifest.id();
    let p = Puppet {
        link,
        key: target,
        swarm,
    };
    p.greet(WebState::Refused).await;
    let all = (0..128).map(|i| SignedPiece::sign(&p.key, &swarm, i, PieceHash([1; 32])));
    p.say(&Message::Have(all.flatten().collect())).await;
    p.link.close().await;
    drop(p);
    let start = Instant::now();
    let r = net.devices[0].result().await.expect("helper");
    assert!(r.complete);
    assert!(start.elapsed() < Duration::from_secs(6));
}

#[tokio::test(start_paused = true)]
async fn the_invitation_carries_the_manifest() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let d = vec![Device::new(0, &origin, 0, &Throttle::new(MIB), true)];
    let m = manifest(&origin, &d, None);
    drop(dir);
    let (a, b, _) = mem::pair(key(0).id(), key(1).id(), &mem::LinkSpec::default());
    let frame = Message::Manifest(m.encoded().clone()).encode();
    a.send(Channel::Control, frame).await.expect("send");
    assert_eq!(invitation(&b, &key(1)).await, Ok(m));
    a.send(Channel::Control, vec![1, 2].into())
        .await
        .expect("send");
    assert!(invitation(&b, &key(1)).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn dropping_the_future_cleans_up() {
    let (dir, origin) = (tmp(), Origin::new(SIZE));
    let d = (0..2)
        .map(|i| Device::new(i, &origin, i as u8, &Throttle::new(MIB), i == 0))
        .collect::<Vec<_>>();
    let mut net = Net::start(dir.path(), manifest(&origin, &d, None), d).await;
    net.devices[0].held(SIZE / 4).await;
    net.devices[1].task.abort();
    assert!(net.devices[1].result_after_abort().await);
    check_clean(&net.devices[1]);
    net.devices[0].result().await.expect("report");
    check_file(&net.devices[0], &origin);
}
