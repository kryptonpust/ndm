//! Several devices in one process, on loopback. The download manager around each is a stand-in
//! that keeps downloads in memory; the real one is tested in `ndm-daemon`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use iroh::endpoint::{Endpoint, VarInt};
use iroh::{EndpointAddr, EndpointId};
use ndm_proto::{
    Capabilities, DeviceSettings, Event, EventEnvelope, FetchState, FetchView, JobAction, JobList,
    JobView, JoinDevices, PairingState, PairingView, Role, StartPairing, SubmitResponse,
    UpdateDevice,
};
use ndm_store::{Store, now_ms};
use ndm_types::{JobId, JobRequest, JobState};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use serde_json::json;
use tokio::sync::broadcast;

use crate::session::{self, ALPN, PAIR_ALPN, Side, close};
use crate::wire::{Answer, Call, Hello, Introduce, Request, SMALL, Welcome};
use crate::*;

// ---------------------------------------------------------------- the harness

/// A download manager whose downloads are all done at once: the "file" is its address.
struct FakeHost {
    dir: PathBuf,
    jobs: Mutex<HashMap<JobId, JobView>>,
    files: Mutex<HashMap<JobId, FinishedFile>>,
    events: broadcast::Sender<EventEnvelope>,
}

fn no_job() -> Refusal {
    Refusal::new(RefusalCode::NotFound, "no such download")
}

impl FakeHost {
    fn new(dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            dir,
            jobs: Mutex::default(),
            files: Mutex::default(),
            events: broadcast::channel(64).0,
        })
    }

    fn set(&self, id: JobId, state: JobState) -> Result<JobView, Refusal> {
        let mut jobs = lock(&self.jobs);
        let j = jobs.get_mut(&id).ok_or_else(no_job)?;
        j.state = state;
        let _ = self.events.send(EventEnvelope {
            epoch: "run".into(),
            seq: 1,
            at_ms: now_ms(),
            event: Event::JobChanged { job: j.clone() },
        });
        Ok(j.clone())
    }

    /// A finished download with this content.
    fn finished(&self, name: &str, data: &[u8]) -> JobId {
        let path = self.dir.join(name);
        std::fs::write(&path, data).expect("write");
        let id = JobId::new();
        let f = FinishedFile {
            path,
            size: data.len() as u64,
            blake3: None,
            finished_at_ms: now_ms(),
        };
        lock(&self.files).insert(id, f);
        id
    }
}

#[async_trait]
impl Host for FakeHost {
    async fn capabilities(&self) -> Capabilities {
        Capabilities {
            version: "test".into(),
            ..Capabilities::default()
        }
    }

    fn download_folder(&self) -> Option<PathBuf> {
        Some(self.dir.clone())
    }

    async fn submit(&self, request: JobRequest, _: bool) -> Result<SubmitResponse, Refusal> {
        let id = JobId::new();
        let job: JobView = serde_json::from_value(json!({
            "id": id, "state": {"state": "queued"}, "request": request, "resolved": null,
            "receipt": null, "created_at_ms": 0, "updated_at_ms": 0,
            "progress": {"job_id": id, "bytes_done": 0, "total": null, "phase": "",
                         "speed_bps": 0, "filename": ""},
        }))
        .expect("view");
        lock(&self.jobs).insert(id, job.clone());
        Ok(SubmitResponse { job, created: true })
    }

    async fn jobs(&self) -> Result<JobList, Refusal> {
        Ok(JobList {
            epoch: "run".into(),
            seq: 0,
            jobs: lock(&self.jobs).values().cloned().collect(),
        })
    }

    async fn job(&self, id: JobId) -> Result<JobView, Refusal> {
        lock(&self.jobs).get(&id).cloned().ok_or_else(no_job)
    }

    async fn control(&self, id: JobId, action: JobAction) -> Result<JobView, Refusal> {
        self.set(
            id,
            match action {
                JobAction::Pause => JobState::Paused,
                JobAction::Resume => JobState::Queued,
                JobAction::Cancel => JobState::Cancelled,
            },
        )
    }

    fn events(&self, _: Option<(String, u64)>) -> BoxStream<'static, EventFrame> {
        let mut live = self.events.subscribe();
        let start = EventFrame::Start {
            epoch: "run".into(),
            seq: 0,
        };
        futures::stream::iter([start])
            .chain(futures::stream::poll_fn(move |cx| {
                let next = std::pin::pin!(live.recv());
                next.poll(cx)
                    .map(|e| e.ok().map(|e| EventFrame::Event { event: Box::new(e) }))
            }))
            .boxed()
    }

    async fn finished_file(&self, id: JobId) -> Result<FinishedFile, Refusal> {
        lock(&self.files).get(&id).cloned().ok_or_else(no_job)
    }
}

struct Node {
    mesh: Mesh,
    host: Arc<FakeHost>,
    store: Store,
    dir: Arc<tempfile::TempDir>,
    ttl: Duration,
}

impl Node {
    fn new() -> Self {
        Self::with_ttl(Duration::from_secs(60))
    }

    fn with_ttl(ttl: Duration) -> Self {
        let dir = Arc::new(tempfile::tempdir().expect("tmp"));
        std::fs::create_dir(dir.path().join("files")).expect("dir");
        let host = FakeHost::new(dir.path().join("files"));
        let store = Store::open_in_memory().expect("store");
        let mesh = start(&dir, ttl, &store, &host);
        Self {
            mesh,
            host,
            store,
            dir,
            ttl,
        }
    }

    /// The daemon stops and starts again.
    async fn restart(&mut self) {
        self.mesh.shutdown().await;
        self.mesh = start(&self.dir, self.ttl, &self.store, &self.host);
    }

    fn id(&self) -> DeviceId {
        self.mesh.this_device().expect("has keys")
    }

    async fn offer(&self, role: Option<Role>, name: &str) -> String {
        let how = StartPairing {
            role,
            name: Some(name.into()),
        };
        let v = self.mesh.start_pairing(how).await.expect("offer");
        v.code.expect("code")
    }

    async fn join(&self, code: &str, name: &str) {
        let how = JoinDevices {
            code: code.into(),
            name: Some(name.into()),
        };
        self.mesh.join(how).await.expect("join");
    }

    async fn pairing(&self, want: PairingState) -> PairingView {
        eventually(|| self.mesh.pairing().filter(|p| p.state == want)).await
    }

    /// Pair `other` with this device, comparing the digits like a careful person.
    async fn pair(&self, other: &Node, name: &str, role: Role) {
        let code = self.offer(Some(role), "first").await;
        other.join(&code, name).await;
        let a = self.pairing(PairingState::Confirm).await;
        let b = other.pairing(PairingState::Confirm).await;
        assert!(a.confirmation.is_some() && a.confirmation == b.confirmation);
        assert_eq!(a.peer.as_deref(), Some(name));
        self.mesh.answer_pairing(true).expect("approve");
        self.pairing(PairingState::Done).await;
        other.pairing(PairingState::Done).await;
    }

    async fn fetched(&self, from: &Node, job: JobId, dir: &str) -> FetchView {
        let dir = self.dir.path().join(dir);
        let v = self.mesh.fetch(from.id(), job, &dir).expect("fetch");
        eventually(|| {
            self.mesh
                .fetch_state(&v.id)
                .filter(|v| !matches!(v.state, FetchState::Connecting | FetchState::Transferring))
        })
        .await
    }

    fn log_has(&self, action: &str, allowed: bool) -> bool {
        let log = self.mesh.log(100).expect("log");
        log.iter()
            .any(|e| e.action == action && e.allowed == allowed)
    }
}

fn start(dir: &tempfile::TempDir, ttl: Duration, store: &Store, host: &Arc<FakeHost>) -> Mesh {
    let mut cfg = MeshConfig::new(MeshNet::Loopback, dir.path().join("mesh-identity.json"));
    cfg.pairing_ttl = ttl;
    Mesh::start(cfg, store.clone(), Arc::clone(host) as Arc<dyn Host>)
}

async fn eventually<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(60); // slow computers copy slowly
    loop {
        if let Some(t) = f() {
            return t;
        }
        assert!(Instant::now() < until, "timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn job(url: &str) -> RemoteJob {
    let r = JobRequest::http_to_dir(url, "").expect("request");
    RemoteJob::from_request(&r, false).expect("job")
}

fn code_of<T: std::fmt::Debug>(r: Result<T, MeshError>) -> RefusalCode {
    match r {
        Err(MeshError::Remote { refusal, .. }) => refusal.code,
        other => panic!("not a refusal: {other:?}"),
    }
}

/// Bytes that are not the same everywhere.
fn content(len: usize) -> Vec<u8> {
    let mut v = vec![0u8; len];
    blake3::Hasher::new().finalize_xof().fill(&mut v);
    v
}

/// An endpoint of someone else's making, with any TLS it likes.
async fn stranger(provider: CryptoProvider) -> Endpoint {
    session::bind(
        iroh::SecretKey::generate(),
        MeshNet::Loopback,
        0,
        None,
        provider,
    )
    .await
    .expect("bind")
}

fn address(n: &Node) -> EndpointAddr {
    n.mesh.inner.node().expect("online").endpoint.addr()
}

// -------------------------------------------------------------------- pairing

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_open_until_pairing_and_it_survives_a_restart() {
    let (mut pc, mut phone) = (Node::new(), Node::new());
    tokio::time::sleep(Duration::from_millis(100)).await;
    for n in [&pc, &phone] {
        assert!(n.mesh.inner.node().is_none(), "no socket before pairing");
        assert!(n.mesh.this_device().is_none(), "not even keys");
        assert!(!n.mesh.list(true).await.expect("list").enabled);
        assert!(matches!(n.mesh.resolve("x"), Err(MeshError::NoGroup)));
    }
    pc.pair(&phone, "phone", Role::Member).await;
    let l = pc.mesh.list(true).await.expect("list");
    assert!(l.enabled);
    let seen: Vec<_> = l
        .devices
        .iter()
        .map(|d| (d.name.as_str(), d.role, d.this, d.online))
        .collect();
    assert_eq!(
        seen,
        [
            ("first", Role::Admin, true, true),
            ("phone", Role::Member, false, true)
        ]
    );
    assert_eq!(
        l.devices[1].capabilities.as_ref().expect("caps").version,
        "test"
    );

    let ports = [address(&pc), address(&phone)];
    pc.restart().await;
    phone.restart().await;
    for n in [&pc, &phone] {
        eventually(|| n.mesh.inner.node()).await;
    }
    assert_eq!(ports, [address(&pc), address(&phone)], "the same ports");
    phone.mesh.jobs(pc.id()).await.expect("found again");
    let l = phone.mesh.list(true).await.expect("list");
    assert_eq!(l.devices.len(), 2);
    assert!(l.devices.iter().all(|d| d.online), "{l:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_code_works_once() {
    let (pc, phone, thief) = (Node::new(), Node::new(), Node::new());
    let code = pc.offer(None, "pc").await;
    phone.join(&code, "phone").await;
    pc.pairing(PairingState::Confirm).await;
    // While the person compares, and after.
    thief.join(&code, "thief").await;
    let v = thief.pairing(PairingState::Failed).await;
    assert!(v.confirmation.is_none(), "it never got that far");
    pc.mesh.answer_pairing(true).expect("approve");
    phone.pairing(PairingState::Done).await;
    thief.join(&code, "thief").await;
    thief.pairing(PairingState::Failed).await;
    assert_eq!(pc.mesh.members().len(), 1);
    assert!(thief.mesh.members().is_empty());
    // Nothing is kept open for a device that is not paired.
    eventually(|| thief.mesh.inner.node().is_none().then_some(())).await;
    assert!(pc.log_has("pair", false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_code_expires() {
    let (pc, phone) = (Node::with_ttl(Duration::from_millis(300)), Node::new());
    let code = pc.offer(None, "pc").await;
    let v = pc.pairing(PairingState::Failed).await;
    assert!(v.error.expect("why").contains("expired"));
    phone.join(&code, "phone").await;
    phone.pairing(PairingState::Failed).await;
    assert!(pc.mesh.members().is_empty());
    eventually(|| pc.mesh.inner.node().is_none().then_some(())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_person_can_say_no_and_a_wrong_secret_does_not_use_up_the_code() {
    let (pc, phone) = (Node::new(), Node::new());
    let code = pc.offer(None, "pc").await;

    // Knows where the PC is, but not the secret.
    let ep = stranger(session::pq_only()).await;
    let conn = ep
        .connect(address(&pc), PAIR_ALPN)
        .await
        .expect("TLS is open to all while pairing");
    let (mut tx, _rx) = conn.open_bi().await.expect("stream");
    let me = Identity::generate().expect("keys");
    let said = json!({"hello": "{}", "mac": "0".repeat(64), "sig": me.sign("x", b"").expect("s")});
    wire::send(&mut tx, &said).await.expect("send");
    conn.closed().await;
    assert_eq!(pc.mesh.pairing().expect("p").state, PairingState::Waiting);

    phone.join(&code, "phone").await;
    pc.pairing(PairingState::Confirm).await;
    pc.mesh.answer_pairing(false).expect("no");
    let v = phone.pairing(PairingState::Failed).await;
    assert!(v.error.expect("why").contains("not approved"));
    pc.pairing(PairingState::Failed).await;
    assert!(pc.mesh.members().is_empty() && phone.mesh.members().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_admins_let_others_in() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let r = phone.mesh.start_pairing(StartPairing::default()).await;
    assert!(matches!(r, Err(MeshError::Refused(_))), "{r:?}");
    // And a device that is in a group does not slip into another.
    let other = Node::new();
    let code = other.offer(None, "other").await;
    let r = phone.mesh.join(JoinDevices { code, name: None }).await;
    assert!(matches!(r, Err(MeshError::Refused(_))), "{r:?}");
    // The only admin cannot go and leave the rest without one.
    assert!(pc.mesh.leave().await.is_err());
    let member = UpdateDevice {
        role: Some(Role::Member),
        ..UpdateDevice::default()
    };
    assert!(pc.mesh.update(pc.id(), &member).is_err());
}

// ------------------------------------------------------------------ transport

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_classical_only_peer_is_refused() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let classical = || CryptoProvider {
        kx_groups: vec![aws_lc_rs::kx_group::X25519],
        ..aws_lc_rs::default_provider()
    };
    // The same endpoint with the hybrid group gets through TLS: what fails below is the
    // key exchange and nothing else.
    let control = stranger(session::pq_only()).await;
    control
        .connect(address(&pc), ALPN)
        .await
        .expect("hybrid TLS works");

    // It dials us.
    let old = stranger(classical()).await;
    for alpn in [ALPN, PAIR_ALPN] {
        let e = old
            .connect(address(&pc), alpn)
            .await
            .expect_err("no classical key exchange");
        let e = format!("{e:?}");
        // TLS alert 40, handshake_failure.
        assert!(e.contains("error 40"), "{e}");
    }
    // We dial it.
    let ours = pc.mesh.inner.node().expect("online");
    let accept = {
        let old = old.clone();
        tokio::spawn(async move {
            let Some(i) = old.accept().await else {
                return false;
            };
            match i.accept() {
                Ok(c) => c.await.is_ok(),
                Err(_) => false,
            }
        })
    };
    let e = ours
        .endpoint
        .connect(old.addr(), ALPN)
        .await
        .expect_err("refused");
    let e = format!("{e:?}");
    assert!(e.contains("NoKxGroupsInCommon"), "{e}");
    assert!(!accept.await.expect("task"), "refused on both sides");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unpaired_node_is_refused() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let group = lock(&pc.mesh.inner.state)
        .group
        .as_ref()
        .expect("group")
        .id()
        .to_owned();
    // It even knows the group's id and a member's device id; its log is one of its own.
    let ep = stranger(session::pq_only()).await;
    let conn = ep.connect(address(&pc), ALPN).await.expect("TLS");
    let (mut tx, mut rx) = conn.open_bi().await.expect("stream");
    let hello = Hello {
        v: wire::V,
        group,
        device: phone.id(),
        nonce: String::new(),
    };
    wire::send(&mut tx, &hello).await.expect("send");
    let w: Welcome = wire::recv(&mut rx, SMALL).await.expect("answer");
    assert!(matches!(w, Welcome::WhoAreYou), "no word about who we are");
    let mallory = Identity::generate().expect("keys");
    let own = group::GroupLog::create(&mallory, "mallory").expect("log");
    let mut entries = own.missing_from(&[]);
    entries.extend(
        lock(&phone.mesh.inner.state)
            .group
            .as_ref()
            .expect("group")
            .missing_from(&[]),
    );
    wire::send(&mut tx, &Introduce { entries })
        .await
        .expect("send");
    let e = session::lost(&conn.closed().await);
    assert!(matches!(e, MeshError::NotPaired), "{e:?}");
    assert_eq!(pc.mesh.members().len(), 1);
    assert!(pc.log_has("connect", false));

    // Of another group: not even that question.
    let conn = ep.connect(address(&pc), ALPN).await.expect("TLS");
    let (mut tx, _rx) = conn.open_bi().await.expect("stream");
    let hello = Hello {
        group: "other".into(),
        ..hello
    };
    wire::send(&mut tx, &hello).await.expect("send");
    let e = session::lost(&conn.closed().await);
    assert!(matches!(e, MeshError::NotPaired), "{e:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_second_key_counts_and_a_proof_fits_one_connection_only() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let (pc_node, phone_node) = (
        pc.mesh.inner.node().expect("n"),
        phone.mesh.inner.node().expect("n"),
    );
    let me = lock(&phone.mesh.inner.state).me.clone().expect("me");
    let keys = me.public().clone();
    let conn = || async {
        phone_node
            .endpoint
            .connect(pc_node.endpoint.addr(), ALPN)
            .await
            .expect("TLS")
    };
    let (one, two) = (conn().await, conn().await);
    let sig = Side::Dial.prove(&me, &one, "a", "b").expect("sign");
    assert!(Side::Dial.check(&keys, &one, "a", "b", &sig).is_ok());
    assert!(Side::Dial.check(&keys, &two, "a", "b", &sig).is_err());
    assert!(Side::Answer.check(&keys, &one, "a", "b", &sig).is_err());
    assert!(Side::Dial.check(&keys, &one, "b", "a", &sig).is_err());

    // Somebody with the phone's Ed25519 key (TLS lets them in as the phone) but without its
    // ML-DSA key: another device's signature in its place.
    let (mut tx, mut rx) = one.open_bi().await.expect("stream");
    let group = lock(&phone.mesh.inner.state)
        .group
        .as_ref()
        .expect("g")
        .id()
        .to_owned();
    let hello = Hello {
        v: wire::V,
        group,
        device: phone.id(),
        nonce: String::new(),
    };
    let mine = serde_json::to_string(&hello).expect("json");
    wire::send_bytes(&mut tx, mine.as_bytes()).await.expect("s");
    let Welcome::Hello { hello, .. } = wire::recv(&mut rx, SMALL).await.expect("answer") else {
        panic!("not greeted");
    };
    let mallory = Identity::generate().expect("keys");
    let good = Side::Dial.prove(&me, &one, &mine, &hello).expect("sign");
    let bad = Side::Dial
        .prove(&mallory, &one, &mine, &hello)
        .expect("sign");
    let mut mixed = serde_json::to_value(&good).expect("json");
    mixed["p"][1] = serde_json::to_value(&bad).expect("json")["p"][1].clone();
    wire::send(&mut tx, &json!({ "sig": mixed }))
        .await
        .expect("s");
    assert!(wire::recv::<Answer>(&mut rx, SMALL).await.is_err());
    let reason = one.closed().await;
    assert!(reason.to_string().contains("security check"), "{reason}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_request_is_rejected() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let pc_dev = phone.mesh.members().remove(0);
    let conn = phone.mesh.inner.connect(&pc_dev).await.expect("conn");
    let say = |r: Request| {
        let conn = Arc::clone(&conn);
        async move {
            let (mut tx, mut rx) = conn.conn.open_bi().await.expect("stream");
            wire::send(&mut tx, &r).await.expect("send");
            wire::recv::<Answer>(&mut rx, SMALL).await.expect("answer")
        }
    };
    let submit = || Call::SubmitJob {
        job: Box::new(job("https://example.org/f")),
    };
    let r = conn.request(submit());
    assert!(matches!(say(r.clone()).await, Answer::Ok(_)));
    let replayed = |a: Answer| matches!(a, Answer::Err(r) if r.code == RefusalCode::Replay);
    assert!(replayed(say(r).await), "the same bytes again");
    assert_eq!(lock(&pc.host.jobs).len(), 1, "and nothing happened");
    // Recorded on an earlier connection, with a number not used on this one.
    let mut old = conn.request(submit());
    old.session = "0".repeat(32);
    assert!(replayed(say(old).await));
    assert_eq!(lock(&pc.host.jobs).len(), 1);
    assert!(pc.log_has("refused", false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_download_the_other_device_cannot_read_says_so() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let pc_dev = phone.mesh.members().remove(0);
    let conn = phone.mesh.inner.connect(&pc_dev).await.expect("conn");
    let (mut tx, mut rx) = conn.conn.open_bi().await.expect("stream");
    let unknown = serde_json::json!({ "call": "something from a later version" });
    wire::send(&mut tx, &unknown).await.expect("send");
    let e = wire::recv::<Answer>(&mut rx, SMALL)
        .await
        .expect_err("no answer");
    assert!(matches!(e, MeshError::Ended), "{e:?}");
    let said = crate::mesh::not_understood("pc", e).to_string();
    assert!(said.contains("update NDM there"), "{said}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn too_many_requests_are_turned_away() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let mut busy = 0;
    for _ in 0..400 {
        if let Err(e) = phone.mesh.jobs(pc.id()).await {
            assert_eq!(code_of::<()>(Err(e)), RefusalCode::Busy);
            busy += 1;
        }
    }
    assert!(busy > 0);
    // Coming back on a new connection does not help: a fresh allowance would do for all of
    // these, while a slow reconnect earns only a few.
    phone.restart_connections();
    let again = (0..150).map(|_| phone.mesh.jobs(pc.id()));
    let again = futures::future::join_all(again).await;
    assert!(again.iter().any(Result::is_err), "a fresh allowance");
    tokio::time::sleep(Duration::from_secs(1)).await;
    phone.mesh.jobs(pc.id()).await.expect("fine again");
}

impl Node {
    /// Every connection breaks.
    fn restart_connections(&self) {
        for pc in lock(&self.mesh.inner.peers).values().flatten() {
            pc.conn.close(VarInt::from_u32(close::BYE), b"cable pulled");
        }
    }
}

// --------------------------------------------------------- the group and roles

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_device_is_out_everywhere() {
    let (pc, laptop, phone) = (Node::new(), Node::new(), Node::new());
    pc.pair(&laptop, "laptop", Role::Member).await;
    pc.pair(&phone, "phone", Role::Member).await;
    // The laptop heard of the phone from the PC.
    eventually(|| (laptop.mesh.members().len() == 2).then_some(())).await;
    // And the phone where the laptop is.
    let known = || phone.store.mesh_peers().expect("peers").len();
    eventually(|| (known() == 2).then_some(())).await;
    phone.mesh.jobs(laptop.id()).await.expect("may ask");
    phone.mesh.jobs(pc.id()).await.expect("may ask");
    let gone = phone.id();
    let old_keys = lock(&phone.mesh.inner.state).me.clone().expect("me");
    pc.mesh.remove(gone).await.expect("remove");
    // Its connections are cut, it is told, and it goes quiet.
    eventually(|| (!pc.mesh.is_connected(gone)).then_some(())).await;
    eventually(|| (laptop.mesh.members().len() == 1).then_some(())).await;
    eventually(|| (!laptop.mesh.is_connected(gone)).then_some(())).await;
    let l = phone.mesh.list(true).await.expect("list");
    assert!(l.removed, "{l:?}");
    assert!(matches!(
        phone.mesh.jobs(pc.id()).await,
        Err(MeshError::Removed)
    ));
    // If it does not care and dials with its old keys, it is refused by everyone.
    let ep = session::bind(
        old_keys.node_key(),
        MeshNet::Loopback,
        0,
        None,
        session::pq_only(),
    )
    .await
    .expect("bind");
    for n in [&pc, &laptop] {
        let conn = ep.connect(address(n), ALPN).await.expect("TLS");
        let e = session::lost(&conn.closed().await);
        assert!(matches!(e, MeshError::Removed), "{e:?}");
    }
    // It cannot be let in again with those keys, but after leaving it can.
    phone.mesh.leave().await.expect("leave");
    assert!(phone.mesh.this_device().is_none());
    pc.pair(&phone, "phone", Role::Member).await;
    assert_ne!(phone.id(), gone);
    phone.mesh.jobs(pc.id()).await.expect("back");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_introduces_itself_to_one_that_has_not_heard() {
    let (pc, mut laptop, phone) = (Node::new(), Node::new(), Node::new());
    pc.pair(&laptop, "laptop", Role::Member).await;
    // The laptop is off while the phone joins, and the PC is off afterwards.
    laptop.mesh.shutdown().await;
    pc.pair(&phone, "phone", Role::Member).await;
    let known = pc.store.mesh_peers().expect("peers");
    pc.mesh.shutdown().await;
    laptop.restart().await;
    assert_eq!(laptop.mesh.members().len(), 1, "knows the PC only");
    let node = eventually(|| laptop.mesh.inner.node()).await;
    drop(known);
    let addrs = node
        .endpoint
        .addr()
        .ip_addrs()
        .map(ToString::to_string)
        .collect();
    phone
        .mesh
        .inner
        .remember_addrs(laptop.id(), addrs)
        .expect("addr");
    phone.mesh.jobs(laptop.id()).await.expect("let in");
    assert_eq!(laptop.mesh.members().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receive_only_receives_only() {
    let (pc, tv) = (Node::new(), Node::new());
    pc.pair(&tv, "tv", Role::ReceiveOnly).await;
    let id = pc.host.finished("secret.txt", b"mine");
    let (m, to) = (&tv.mesh, pc.id());
    let no = RefusalCode::Forbidden;
    assert_eq!(
        code_of(m.submit(to, job("https://example.org/f")).await),
        no
    );
    assert_eq!(code_of(m.jobs(to).await), no);
    assert_eq!(code_of(m.job(to, id).await), no);
    assert_eq!(code_of(m.control(to, id, JobAction::Cancel).await), no);
    assert_eq!(code_of(m.job_events(to, None).await.map(|_| ())), no);
    assert_eq!(code_of(m.open_channel(to, "echo/1").await.map(|_| ())), no);
    let v = tv.fetched(&pc, id, "in").await;
    assert_eq!(v.state, FetchState::Failed);
    assert!(lock(&pc.host.jobs).is_empty());
    assert!(pc.log_has("submit", false) && pc.log_has("file info", false));
    // The other way round it works.
    pc.mesh
        .submit(tv.id(), job("https://example.org/f"))
        .await
        .expect("tv takes it");
    // A role given later counts at once.
    let member = UpdateDevice {
        role: Some(Role::Member),
        name: Some("big tv".into()),
    };
    pc.mesh.update(tv.id(), &member).expect("role");
    m.submit(to, job("https://example.org/f"))
        .await
        .expect("now");
    assert_eq!(pc.mesh.resolve("BIG tv").expect("name").role, Role::Member);
}

// ------------------------------------------------------------------ downloads

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starting_following_and_controlling_a_download_over_there() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let mut events = phone.mesh.job_events(pc.id(), None).await.expect("events");
    assert!(matches!(
        events.next().await,
        Ok(Some(EventFrame::Start { .. }))
    ));
    let mut j = job("https://example.org/f");
    j.subfolder = Some("models".into());
    let r = phone.mesh.submit(pc.id(), j).await.expect("submit");
    let dest = &r.job.request.dest;
    let want = ndm_types::Destination::Dir {
        path: pc.host.dir.join("models"),
    };
    assert_eq!(*dest, want);
    let v = phone
        .mesh
        .control(pc.id(), r.job.id, JobAction::Pause)
        .await
        .expect("pause");
    assert_eq!(v.state, JobState::Paused);
    let Ok(Some(EventFrame::Event { event })) = events.next().await else {
        panic!("no event");
    };
    assert!(matches!(event.event, Event::JobChanged { job } if job.state == JobState::Paused));
    let list = phone.mesh.jobs(pc.id()).await.expect("jobs");
    assert_eq!(list.jobs.len(), 1);
    for action in ["submit", "pause", "list", "follow"] {
        assert!(pc.log_has(action, true), "{action}");
    }
    let log = pc.mesh.log(100).expect("log");
    let line = log.iter().find(|e| e.action == "submit").expect("line");
    assert_eq!(line.device, "phone");
    assert_eq!(line.job_id, Some(r.job.id.to_string()));
    assert_eq!(line.detail, "https://example.org/f");

    // This device's own word is the last one.
    let mut out = job("https://example.org/f");
    out.subfolder = Some("../..".into());
    assert_eq!(
        code_of(phone.mesh.submit(pc.id(), out).await),
        RefusalCode::BadRequest
    );
    let closed = DeviceSettings {
        accept_jobs: false,
        ..DeviceSettings::default()
    };
    pc.mesh.set_settings(closed).await.expect("settings");
    let r = phone.mesh.submit(pc.id(), job("https://example.org/g"));
    assert_eq!(code_of(r.await), RefusalCode::Forbidden);
    assert_eq!(lock(&pc.host.jobs).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_continues_after_an_interruption() {
    let (mut pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let data = content(150 << 20);
    let id = pc.host.finished("film.mkv", &data);
    let dir = phone.dir.path().join("in");
    let running = |v: &FetchView| {
        let v = phone.mesh.fetch_state(&v.id).expect("known");
        assert_ne!(v.state, FetchState::Done, "too fast to interrupt");
        (v.bytes_done > 8 << 20).then_some(v)
    };

    // The person stops it, and asks again after the other daemon was restarted.
    let v = phone.mesh.fetch(pc.id(), id, &dir).expect("fetch");
    let again = phone.mesh.fetch(pc.id(), id, &dir).expect("the same");
    assert_eq!(v.id, again.id);
    eventually(|| running(&v)).await;
    assert!(phone.mesh.stop_fetch(&v.id));
    eventually(|| {
        let v = phone.mesh.fetch_state(&v.id)?;
        (v.state == FetchState::Stopped).then_some(())
    })
    .await;
    pc.restart().await;
    eventually(|| pc.mesh.inner.node()).await;

    // The connection breaks: it goes on by itself.
    let v = phone.mesh.fetch(pc.id(), id, &dir).expect("fetch");
    let first = eventually(|| running(&v)).await.resumed_from;
    assert!(first >= 8 << 20, "the first {first} bytes were kept");
    let before = eventually(|| {
        let v = running(&v)?;
        (v.bytes_done > first + (8 << 20)).then_some(v.bytes_done)
    })
    .await;
    phone.restart_connections();
    let v = phone.fetched(&pc, id, "in").await;
    assert_eq!(v.state, FetchState::Done, "{:?}", v.error);
    assert!(v.resumed_from >= before, "{} {before}", v.resumed_from);
    let path = PathBuf::from(v.path.expect("path"));
    assert_eq!(path, dir.join("film.mkv"));
    let got = std::fs::read(&path).expect("read");
    let at = got.iter().zip(&data).position(|(a, b)| a != b);
    assert_eq!((got.len(), at), (data.len(), None), "identical");
    assert_eq!(
        v.blake3.expect("sum"),
        blake3::hash(&data).to_hex().as_str()
    );
    assert_eq!(
        std::fs::read_dir(&dir).expect("dir").count(),
        1,
        "no parts left"
    );
    assert!(pc.log_has("fetch", true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_what_was_downloaded_is_handed_out_and_damage_is_noticed() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let data = content(3 << 20);
    let id = pc.host.finished("a.bin", &data);

    // A part from an earlier try that is not what it should be.
    let sum = blake3::hash(&data).to_hex();
    let dir = phone.dir.path().join("in");
    std::fs::create_dir(&dir).expect("dir");
    let part = dir.join(format!(".ndm-{id}-{}.part", &sum[..32]));
    std::fs::write(&part, vec![9u8; 1 << 20]).expect("part");
    let v = phone.fetched(&pc, id, "in").await;
    assert_eq!(v.state, FetchState::Done, "{:?}", v.error);
    assert!(std::fs::read(dir.join("a.bin")).expect("read") == data);
    // The same name again does not replace anything.
    let v = phone.fetched(&pc, id, "in").await;
    assert_eq!(
        v.path.expect("path"),
        dir.join("a (1).bin").to_string_lossy()
    );

    let failed = async |id| {
        let v = phone.fetched(&pc, id, "in").await;
        assert_eq!(v.state, FetchState::Failed);
        v.error.expect("why")
    };
    assert!(failed(JobId::new()).await.contains("no such download"));
    // Edited since, replaced by a link to something else, gone.
    let path = pc.host.dir.join("a.bin");
    let later = std::time::SystemTime::now() + Duration::from_secs(60);
    let f = std::fs::File::options()
        .write(true)
        .open(&path)
        .expect("open");
    f.set_modified(later).expect("touch");
    assert!(failed(id).await.contains("changed"));
    #[cfg(unix)]
    {
        let secret = pc.dir.path().join("mesh-identity.json");
        std::fs::remove_file(&path).expect("rm");
        std::os::unix::fs::symlink(&secret, &path).expect("link");
        assert!(failed(id).await.contains("no longer"));
    }
    std::fs::remove_file(&path).expect("rm");
    assert!(failed(id).await.contains("no longer"));
}

// ------------------------------------------------------------------- channels

struct Echo(AtomicUsize);

#[async_trait]
impl ChannelHandler for Echo {
    async fn accept(&self, mut channel: Channel) {
        self.0.fetch_add(1, Ordering::Relaxed);
        while let Ok(Some(m)) = channel.recv().await {
            if channel.send(&m).await.is_err() {
                return;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn channels_carry_messages_both_ways() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let none = phone.mesh.open_channel(pc.id(), "echo/1").await;
    assert_eq!(code_of(none.map(|_| ())), RefusalCode::NotFound);
    let echo = Arc::new(Echo(AtomicUsize::new(0)));
    pc.mesh
        .register_channel("echo/1", Arc::clone(&echo) as Arc<dyn ChannelHandler>);
    let ch = phone
        .mesh
        .open_channel(pc.id(), "echo/1")
        .await
        .expect("ch");
    assert_eq!(ch.peer(), pc.id());
    let (mut tx, mut rx) = ch.split();
    let piece = content(8 << 20);
    let send = async {
        tx.send(b"").await.expect("empty");
        tx.send(&piece).await.expect("large");
        assert!(tx.send(&vec![0; MAX_CHANNEL_MESSAGE + 1]).await.is_err());
        tx.finish();
    };
    let recv = async {
        assert_eq!(rx.recv().await.expect("recv"), Some(Bytes::new()));
        assert!(rx.recv().await.expect("recv").expect("some") == piece);
        assert_eq!(rx.recv().await.expect("recv"), None, "finished");
    };
    futures::join!(send, recv);
    assert_eq!(echo.0.load(Ordering::Relaxed), 1);

    let sig = phone.mesh.sign("NDM-SWARM-PIECE-V1", b"x").expect("sign");
    let ok = |ctx: &str, m: &[u8]| pc.mesh.verify(phone.id(), ctx, m, &sig);
    assert!(ok("NDM-SWARM-PIECE-V1", b"x"));
    assert!(!ok("NDM-SWARM-PIECE-V1", b"y") && !ok("NDM-SWARM-HAVE-V1", b"x"));
    assert!(phone.mesh.sign("NDM-GROUP-ENTRY-V1", b"x").is_err());

    // A device that is taken out loses its channels.
    let mut ch = phone
        .mesh
        .open_channel(pc.id(), "echo/1")
        .await
        .expect("ch");
    pc.mesh.remove(phone.id()).await.expect("remove");
    let cut = tokio::time::timeout(Duration::from_secs(5), ch.recv()).await;
    assert!(cut.expect("at once").is_err());
    assert!(!ok("NDM-SWARM-PIECE-V1", b"x"), "nor does its word count");
}

#[test]
fn node_ids_are_the_ed25519_key() {
    let me = Identity::generate().expect("keys");
    let id: EndpointId = me.public().node().expect("node");
    assert_eq!(id, me.node_key().public());
}

/// A seal that stopped working, as when the keystore was cleared.
struct Broken;

impl KeySeal for Broken {
    fn seal(&self, plain: &[u8]) -> std::io::Result<Vec<u8>> {
        Ok(plain.to_vec())
    }
    fn open(&self, _: &[u8]) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::other("the keystore says no"))
    }
}

#[tokio::test]
async fn keys_that_cannot_be_opened_are_not_replaced_by_pairing() {
    let dir = tempfile::tempdir().expect("tmp");
    let file = dir.path().join("mesh-identity.json");
    let keys = Identity::generate().expect("keys");
    keys.save(&file, None).expect("save");
    let before = std::fs::read(&file).expect("read");
    let mut cfg = MeshConfig::new(MeshNet::Loopback, file.clone());
    cfg.seal = Some(Arc::new(Broken));
    let host = FakeHost::new(dir.path().to_path_buf());
    let store = Store::open_in_memory().expect("store");
    let mesh = Mesh::start(cfg, store, host as Arc<dyn Host>);
    assert!(mesh.this_device().is_none());
    let how = StartPairing {
        role: None,
        name: Some("pc".into()),
    };
    let e = mesh.start_pairing(how).await.expect_err("no new keys");
    assert!(e.to_string().contains("cannot be used"), "{e}");
    assert_eq!(std::fs::read(&file).expect("read"), before);
}

// ------------------------------------------- what must not get in, or get large

/// A node with keys of its own says it is `claims` and shows `entries`. True if it was taken
/// for a member.
async fn introduce(to: &Node, claims: DeviceId, entries: Vec<group::SignedEntry>) -> bool {
    let group = lock(&to.mesh.inner.state)
        .group
        .as_ref()
        .expect("group")
        .id()
        .to_owned();
    let ep = stranger(session::pq_only()).await;
    let conn = ep.connect(address(to), ALPN).await.expect("TLS");
    let (mut tx, mut rx) = conn.open_bi().await.expect("stream");
    let hello = Hello {
        v: wire::V,
        group,
        device: claims,
        nonce: String::new(),
    };
    wire::send(&mut tx, &hello).await.expect("send");
    let w: Welcome = wire::recv(&mut rx, SMALL).await.expect("answer");
    assert!(matches!(w, Welcome::WhoAreYou));
    wire::send(&mut tx, &Introduce { entries })
        .await
        .expect("send");
    wire::recv::<Welcome>(&mut rx, SMALL).await.is_ok()
}

fn hashes(n: &Node) -> Vec<String> {
    lock(&n.mesh.inner.state)
        .group
        .as_ref()
        .expect("group")
        .hashes()
}

/// A device's own copy of the group, to sign with as it likes.
fn copy_of(n: &Node) -> (Arc<Identity>, group::GroupLog) {
    let st = lock(&n.mesh.inner.state);
    let log = st.group.clone().expect("group");
    (st.me.clone().expect("keys"), log)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_device_cannot_slip_entries_in_with_new_keys() {
    let (pc, phone, old) = (Node::new(), Node::new(), Node::new());
    // Without another device nothing would be listening.
    pc.pair(&phone, "phone", Role::Member).await;
    pc.pair(&old, "old", Role::Admin).await;
    let (me, mut log) = copy_of(&old);
    pc.mesh.remove(old.id()).await.expect("remove");
    let before = hashes(&pc);
    // Dated before it heard of its removal: it removes the owner.
    let mut removal = log.clone();
    removal.remove(&me, pc.id()).expect("sign");
    assert!(!introduce(&pc, pc.id(), removal.missing_from(&[])).await);
    // Or it floods the log with names.
    for i in 0..20 {
        log.rename(&me, pc.id(), &format!("n{i}")).expect("sign");
    }
    assert!(!introduce(&pc, pc.id(), log.missing_from(&[])).await);
    assert_eq!(hashes(&pc), before, "nothing was stored");
    assert_eq!(pc.store.group_log().expect("stored").len(), before.len());
    assert!(!pc.mesh.is_removed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_removed_device_hands_over_is_not_stored() {
    let (pc, old) = (Node::new(), Node::new());
    pc.pair(&old, "old", Role::Admin).await;
    let (me, mut log) = copy_of(&old);
    pc.mesh.remove(old.id()).await.expect("remove");
    let before = hashes(&pc);
    log.remove(&me, pc.id()).expect("sign");
    pc.mesh
        .inner
        .take_entries(old.id(), log.missing_from(&[]))
        .await
        .expect("no error");
    assert_eq!(hashes(&pc), before);
    assert!(!pc.mesh.is_removed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_registered_channel_names_are_written_down() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let name = "x".repeat(100_000);
    let r = phone.mesh.open_channel(pc.id(), &name).await;
    assert_eq!(code_of(r.map(|_| ())), RefusalCode::NotFound);
    let log = pc.mesh.log(10).expect("log");
    assert_eq!(log[0].action, "unknown channel", "{log:?}");
    assert!(log[0].detail.len() < 200);
    pc.mesh.note(phone.id(), &name, true, "");
    assert_eq!(pc.mesh.log(1).expect("log")[0].action.len(), 64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_is_refused_at_once_when_none_is_open() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let ep = stranger(session::pq_only()).await;
    let conn = ep.connect(address(&pc), PAIR_ALPN).await.expect("TLS");
    let closed = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
    let e = session::lost(&closed.expect("at once"));
    assert!(matches!(e, MeshError::NotPaired), "{e:?}");
}

#[tokio::test]
async fn going_offline_late_does_not_cut_off_a_pairing_that_has_begun() {
    let pc = Node::new();
    pc.offer(None, "pc").await;
    let inner = &pc.mesh.inner;
    // Something finds that there is nothing to be online for, and has to wait its turn.
    let turn = inner.switching.lock().await;
    let begun = lock(&inner.pairing).take();
    let late = tokio::spawn({
        let inner = Arc::clone(inner);
        async move { inner.settle().await }
    });
    tokio::task::yield_now().await;
    *lock(&inner.pairing) = begun;
    drop(turn);
    late.await.expect("settled");
    assert!(inner.node().is_some(), "still online");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn silent_pairing_calls_keep_their_places() {
    let pc = Node::new();
    pc.offer(None, "pc").await;
    let ep = stranger(session::pq_only()).await;
    let mut silent = Vec::new();
    for _ in 0..32 {
        silent.push(ep.connect(address(&pc), PAIR_ALPN).await.expect("TLS"));
    }
    let more =
        tokio::time::timeout(Duration::from_secs(5), ep.connect(address(&pc), PAIR_ALPN)).await;
    assert!(!matches!(more, Ok(Ok(_))), "no place for one more");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_are_read_for_a_checksum_only_a_few_at_a_time() {
    let (pc, phone) = (Node::new(), Node::new());
    pc.pair(&phone, "phone", Role::Member).await;
    let id = pc.host.finished("f.bin", b"some content");
    let turns = Arc::clone(&pc.mesh.inner.limits.hashing);
    let all = turns.available_permits() as u32;
    let held = turns.acquire_many_owned(all).await.expect("turns");
    let dir = phone.dir.path().join("in");
    let v = phone.mesh.fetch(pc.id(), id, &dir).expect("fetch");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let now = phone.mesh.fetch_state(&v.id).expect("state");
    assert_eq!(now.state, FetchState::Connecting, "{now:?}");
    drop(held);
    eventually(|| {
        phone
            .mesh
            .fetch_state(&v.id)
            .filter(|v| v.state == FetchState::Done)
    })
    .await;
}

#[tokio::test]
async fn a_device_can_have_only_so_much_on_the_way() {
    let server = stranger(session::pq_only()).await;
    let client = stranger(session::pq_only()).await;
    let addr = server.addr();
    let accept = tokio::spawn(async move {
        let conn = server.accept().await.expect("call").await.expect("conn");
        conn.closed().await;
    });
    let conn = client.connect(addr, ALPN).await.expect("TLS");
    // Nothing is read over there: what goes out is what the windows allow.
    let chunk = vec![0u8; 64 << 10];
    let mut sent = 0;
    let mut streams = Vec::new();
    for _ in 0..40 {
        let (mut tx, rx) = conn.open_bi().await.expect("stream");
        while let Ok(Ok(n)) =
            tokio::time::timeout(Duration::from_millis(200), tx.write(&chunk)).await
        {
            sent += n;
        }
        streams.push((tx, rx));
    }
    assert!(sent > 8 << 20, "{sent}");
    assert!(sent <= 16 << 20, "{sent}");
    accept.abort();
}
