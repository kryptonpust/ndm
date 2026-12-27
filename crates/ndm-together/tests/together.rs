//! Downloads with several devices, from the request to the file and the record of who did
//! what. No test asserts how long something takes: the computer may be busy.
#![allow(missing_docs, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use base64::Engine as _;
use common::server::Server;
use common::*;
use ndm_engine::JobOutcome;
use ndm_proto::{DeviceSettings, Role, UpdateDevice};
use ndm_swarm::{Power, Throttle};
use url::Url;

/// These tests measure speeds: one at a time.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Two paired devices on lines of their own.
async fn two() -> (Node, Node) {
    let (pc, phone) = (Node::new("pc").await, Node::new("phone").await);
    pc.pair(&phone).await;
    pc.on_line("fibre").await;
    phone.on_line("5g").await;
    (pc, phone)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_lines_are_faster_and_it_is_on_record_who_did_what() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(80, &[("pc", 8), ("phone", 8)]).await;
    let began = Instant::now();
    let mut req = pc.request(&url);
    req.policy.hash = Some(true);
    let job = pc.start(&req);
    let id = job.id;
    let r = job.done(&s).await;
    // Alone it takes 10 s.
    eprintln!("80 MiB on two lines of 8 MiB/s: {:?}", began.elapsed());
    assert_eq!(r.blake3, blake3::hash(&s.data).to_hex().to_string());
    assert_eq!(r.sha256.len(), 64);

    let info = pc.info(id);
    assert_eq!(info.note, None);
    let [me, other] = info.devices.as_slice() else {
        panic!("{info:?}");
    };
    assert!(me.this && me.name == "pc" && other.name == "phone" && !other.this);
    assert_eq!(me.bytes + other.bytes, s.data.len() as u64);
    assert!(other.bytes > 16 * MIB as u64, "{info:?}");
    let marked: u64 = info.parts.iter().map(|p| p.end - p.start).sum();
    assert_eq!(marked, other.bytes, "its parts are marked");
    assert!(info.parts.iter().all(|p| p.device == 1));
    assert!(sent(&s)["phone"] >= other.bytes);
    assert!(total(&s) < 1.15, "{}", total(&s));

    phone.is_clean().await;
    let log = phone.mesh.log(20).expect("log");
    let help = log
        .iter()
        .find(|e| e.action == "help")
        .expect("written down");
    assert!(help.allowed && help.device == "pc" && help.detail.contains("/file.bin"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_devices() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let laptop = Node::new("laptop").await;
    pc.pair(&laptop).await;
    laptop.on_line("office").await;
    let (s, url) = source(80, &[("pc", 6), ("phone", 6), ("laptop", 6)]).await;
    let job = pc.start(&pc.request(&url));
    let id = job.id;
    job.done(&s).await;
    let info = pc.info(id);
    assert_eq!(info.devices.len(), 3, "{info:?}");
    assert!(
        info.devices.iter().all(|d| d.bytes > 5 * MIB as u64),
        "{info:?}"
    );
    for n in [&phone, &laptop] {
        n.is_clean().await;
    }
}

/// Why it went on alone, and that it did so without anything from the others.
async fn alone(pc: &Node, s: &Server, url: &Url, says: &str) {
    let job = pc.start(&pc.request(url));
    let id = job.id;
    job.done(s).await;
    let info = pc.info(id);
    let note = info.note.clone().unwrap_or_default();
    assert!(
        note.starts_with("Only this device: ") && note.contains(says),
        "{note:?}"
    );
    assert!(info.devices.is_empty(), "{info:?}");
    assert_eq!(sent(s).keys().collect::<Vec<_>>(), ["pc"]);
    assert!(
        total(s) < 1.05,
        "{says}: {} {:?}",
        total(s),
        pc.store.load_segments(id)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn it_goes_on_alone_and_says_why() {
    let _one = ONE.lock().await;
    // Nobody is paired.
    let lonely = Node::new("pc").await;
    let (s, url) = source(6, &[("pc", 20)]).await;
    alone(&lonely, &s, &url, "no other device is paired").await;

    let (pc, phone) = two().await;
    type Change = fn(&mut DeviceSettings);
    let cases: [(&str, Change); 2] = [
        ("share one internet line", |s| s.line = Some("fibre".into())),
        ("switched off", |s| s.help = false),
    ];
    for (says, change) in cases {
        let old = phone.mesh.settings();
        phone.set(change).await;
        // Slow enough that the answer comes before the end.
        let (s, url) = source(12, &[("pc", 8)]).await;
        alone(&pc, &s, &url, says).await;
        phone.set(|s| *s = old).await;
    }
    for (power, says) in [((true, false), "metered"), ((false, true), "battery")] {
        phone.power.send_replace(Power {
            metered: power.0,
            low_battery: power.1,
        });
        let (s, url) = source(12, &[("pc", 8)]).await;
        alone(&pc, &s, &url, says).await;
    }
    phone.power.send_replace(Power::default());

    let (s, url) = source(3, &[("pc", 20)]).await;
    alone(&pc, &s, &url, "the file is small").await;

    phone.stop().await;
    let (s, url) = source(80, &[("pc", 8)]).await;
    alone(&pc, &s, &url, "cannot be reached").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logins_stay_here() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(6, &[]).await;
    let mut r = pc.request(&url);
    r.headers.push(("Authorization".into(), "Bearer x".into()));
    let job = pc.start(&r);
    let id = job.id;
    job.done(&s).await;
    let note = pc.info(id).note.expect("note");
    assert!(note.contains("needs your login"), "{note}");
    assert!(
        phone
            .mesh
            .log(9)
            .expect("log")
            .iter()
            .all(|e| e.action != "help")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_without_versions_or_ranges() {
    let _one = ONE.lock().await;
    let (pc, _phone) = two().await;
    let mut s = Server::new(data(6 * MIB));
    s.no_ranges = true;
    let (s, url) = s.start().await;
    let job = pc.start(&pc.request(&url));
    let id = job.id;
    job.done(&s).await;
    let note = pc.info(id).note.expect("note");
    assert!(note.contains("cannot send parts"), "{note}");

    let s = Server::new(data(6 * MIB));
    s.etag.lock().expect("etag").clear();
    let (s, url) = s.start().await;
    let job = pc.start(&pc.request(&url));
    let id = job.id;
    job.done(&s).await;
    let note = pc.info(id).note.expect("note");
    assert!(note.contains("versions"), "{note}");
}

/// Both are on the same line, and nothing gave that away beforehand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_adds_nothing_is_left_out() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let mut s = Server::new(data(110 * MIB));
    let line = Throttle::new(8 * MIB as u64);
    s.lines.insert("pc".into(), line.clone());
    s.lines.insert("phone".into(), line);
    let (s, url) = s.start().await;
    let job = pc.start(&pc.request(&url));
    let id = job.id;
    job.done(&s).await;
    let note = pc.info(id).note.expect("note");
    assert!(
        note.contains("did not make it faster") || note.contains("too slow"),
        "{note}"
    );
    assert!(total(&s) < 1.12, "{}", total(&s));
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_device_is_left_out() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let mut s = Server::new(data(130 * MIB));
    s.lines.insert("pc".into(), Throttle::new(10 * MIB as u64));
    s.lines
        .insert("phone".into(), Throttle::new(MIB as u64 / 3));
    let (s, url) = s.start().await;
    let job = pc.start(&pc.request(&url));
    let id = job.id;
    job.done(&s).await;
    let info = pc.info(id);
    let note = info.note.clone().unwrap_or_default();
    assert!(
        note.contains("too slow") || note.contains("did not make it faster"),
        "{info:?}"
    );
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_is_taken_out_of_the_group_stops_at_once() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(80, &[("pc", 6), ("phone", 6)]).await;
    let mut job = pc.start(&pc.request(&url));
    let id = job.id;
    job.reaches(40 * MIB).await;
    assert_eq!(phone.together.helping(), 1);
    let phone_id = phone.mesh.this_device().expect("id");
    pc.mesh.remove(phone_id).await.expect("remove");
    let at = Instant::now();
    phone.is_clean().await;
    assert!(at.elapsed() < Duration::from_secs(20), "{:?}", at.elapsed());
    let then = sent(&s)["phone"];
    job.done(&s).await;
    assert!(sent(&s)["phone"] - then < 2 * MIB as u64);
    let info = pc.info(id);
    assert!(info.devices[1].bytes > 0, "what it did is kept: {info:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_only_receive_any_more_stops_helping() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(160, &[("pc", 6), ("phone", 6)]).await;
    let mut job = pc.start(&pc.request(&url));
    job.reaches(40 * MIB).await;
    assert_eq!(phone.together.helping(), 1);
    let change = UpdateDevice {
        role: Some(Role::ReceiveOnly),
        name: None,
    };
    let phone_id = phone.mesh.this_device().expect("id");
    pc.mesh.update(phone_id, &change).expect("role");
    let at = Instant::now();
    phone.is_clean().await;
    assert!(at.elapsed() < Duration::from_secs(20), "{:?}", at.elapsed());
    let then = sent(&s)["phone"];
    job.done(&s).await;
    assert!(sent(&s)["phone"] - then < 2 * MIB as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_whose_battery_gets_low_stops_and_the_download_completes() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(160, &[("pc", 6), ("phone", 6)]).await;
    let mut job = pc.start(&pc.request(&url));
    let id = job.id;
    job.reaches(40 * MIB).await;
    assert_eq!(phone.together.helping(), 1);
    phone.power.send_replace(Power {
        metered: false,
        low_battery: ndm_proto::low_battery(Some(true), Some(19)),
    });
    let then = sent(&s)["phone"];
    // Compares the file with what the server has.
    job.done(&s).await;
    // It looks every 2 s and may finish what it has under way. Going on, it would have
    // fetched about half of the remaining 120 MiB.
    let more = sent(&s)["phone"] - then;
    assert!(more < 30 * MIB as u64, "{more}");
    assert!(pc.info(id).devices[1].bytes > 0, "what it did is kept");
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_that_dies_is_replaced_by_this_device() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(80, &[("pc", 6), ("phone", 6)]).await;
    let mut job = pc.start(&pc.request(&url));
    job.reaches(40 * MIB).await;
    assert_eq!(phone.together.helping(), 1);
    phone.stop().await;
    job.done(&s).await;
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_that_comes_back_helps_again() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(120, &[("pc", 6), ("phone", 6)]).await;
    let mut job = pc.start(&pc.request(&url));
    let id = job.id;
    job.reaches(30 * MIB).await;
    let phone = phone.restart().await;
    let before = sent(&s)["phone"];
    job.done(&s).await;
    let after = sent(&s)["phone"];
    assert!(after > before + 5 * MIB as u64, "{before} and {after}");
    assert_eq!(pc.info(id).note, None);
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_and_a_restart_of_the_wanting_device() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(100, &[("pc", 6), ("phone", 6)]).await;
    let mut job = pc.start(&pc.request(&url));
    let id = job.id;
    job.reaches(35 * MIB).await;
    job.pause.cancel();
    assert_eq!(job.task.await.expect("task"), JobOutcome::Paused);
    phone.is_clean().await;
    let segs = pc.store.load_segments(id).expect("segments");
    let there: u64 = segs.iter().map(|s| s.done).sum();
    assert!(
        there > 15 * MIB as u64,
        "the list shows what is there: {there}"
    );

    // Goes on, and dies without a word this time.
    let mut job = pc.run(id);
    job.reaches(60 * MIB).await;
    job.task.abort();
    let _ = job.task.await;
    let pc = pc.restart().await;
    let job = pc.run(id);
    job.done(&s).await;
    let info = pc.info(id);
    assert_eq!(
        info.devices.iter().map(|d| d.bytes).sum::<u64>(),
        s.data.len() as u64
    );
    // How much the other one managed in between depends on the computer.
    assert!(
        info.devices.len() == 2 && info.devices[1].bytes > 0,
        "{info:?}"
    );
    // The abort loses the pieces under way, up to 12 of 2 MiB.
    assert!(total(&s) < 1.4, "{}", total(&s));
    phone.is_clean().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_chosen_devices_are_asked() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let (s, url) = source(6, &[]).await;
    let mut r = pc.request(&url);
    r.policy.together = Some(ndm_types::Together {
        devices: Some(vec!["d1-00000000000000000000000000000000".into()]),
    });
    let job = pc.start(&r);
    let id = job.id;
    job.done(&s).await;
    assert!(pc.info(id).note.expect("note").contains("chosen devices"));
    assert!(phone.mesh.log(9).expect("log").is_empty());
}

/// Keys of a device as a swarm wants them, to sign a request by hand.
struct Keys(ndm_mesh::Mesh);

impl ndm_swarm::Identity for Keys {
    fn id(&self) -> ndm_swarm::DeviceId {
        ndm_swarm::DeviceId(*self.0.this_device().expect("keys").as_bytes())
    }
    fn sign(&self, context: &str, message: &[u8]) -> Option<[u8; 64]> {
        self.0.sign(context, message).ok()
    }
    fn verify(&self, _: ndm_swarm::DeviceId, _: &str, _: &[u8], _: &[u8; 64]) -> bool {
        false
    }
    fn is_member(&self, _: ndm_swarm::DeviceId) -> bool {
        true
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn larger_pieces_than_usual_are_not_held_for_others() {
    let _one = ONE.lock().await;
    let (pc, phone) = two().await;
    let me = Keys(pc.mesh.clone());
    let url: Url = "https://example.org/f".parse().expect("url");
    let source =
        ndm_swarm::Source::new(url, 64 << 20, Some("\"v1\"".into()), None).expect("source");
    let by = ndm_swarm::Identity::id(&me);
    let phone_id = phone.mesh.this_device().expect("id");
    for (piece, answer) in [
        (ndm_swarm::DEFAULT_PIECE_SIZE, "yes"),
        (2 * ndm_swarm::DEFAULT_PIECE_SIZE, "no"),
    ] {
        let manifest = ndm_swarm::Manifest::new(source.clone(), piece, None, vec![by], by)
            .and_then(|m| m.sign(&me))
            .expect("manifest");
        let text = base64::engine::general_purpose::STANDARD.encode(manifest.encoded());
        let mut ch = pc
            .mesh
            .open_channel(phone_id, "swarm/1/ask")
            .await
            .expect("channel");
        let ask = serde_json::json!({ "manifest": text }).to_string();
        ch.send(ask.as_bytes()).await.expect("send");
        let said = ch.recv().await.expect("answer").expect("answer");
        let said: serde_json::Value = serde_json::from_slice(&said).expect("json");
        assert_eq!(said["answer"], answer, "{piece}: {said}");
    }
}
