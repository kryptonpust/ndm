//! Letting a new device in.
//!
//! The existing device shows a code (text or QR) with its address, the fingerprint of its two
//! keys and a random 256-bit secret. The code works once and for two minutes.
//!
//! ```text
//! new device                                              existing device
//!   ── TLS (X25519MLKEM768), to exactly the node in the code ──►
//!   ── keys, name, MAC(secret, this TLS session), signatures ──►   the secret is used up
//!   ◄── keys, name, MAC(secret, this TLS session), signatures ──   keys match the fingerprint
//!            both show the same six digits; a person compares and approves
//!   ◄──────────────── the group log with the new entry ─────────
//! ```
//!
//! The new device cannot be tricked into another group: it knows from the code whom to
//! expect. Someone who photographed the code could answer it first; then the digits on the
//! existing device belong to that someone, the new device shows none, and a person who
//! compares does not approve.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{EndpointAddr, EndpointId};
use ndm_proto::{JoinDevices, PairingState, PairingView, Role, StartPairing};
use ndm_store::now_ms;
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::group::{GroupLog, SignedEntry, clean_name};
use crate::identity::{DeviceId, Identity};
use crate::mesh::{HANDSHAKE, Inner, persist};
use crate::session::{self, PAIR_ALPN, binding, close};
use crate::wire::{self, Answer, PairHello, PairVerdict, SMALL, SignedPairHello, recv, send};
use crate::{Mesh, MeshError, lock};

const PREFIX: &str = "ndm-pair-1:";
/// How long a person has to compare the digits.
const DECIDE: Duration = Duration::from_secs(120);

type Secret = Zeroizing<[u8; 32]>;

/// A pairing, on either side.
pub(crate) struct Pairing {
    /// Tells this pairing from the ones before and after it.
    id: u64,
    view: PairingView,
    /// Taken by the first device that proves it knows it.
    secret: Option<Secret>,
    expires: Instant,
    role: Role,
    /// Name for this device, if it has no group yet.
    own_name: String,
    decide: Option<oneshot::Sender<bool>>,
    stop: CancellationToken,
}

impl Pairing {
    /// Something may still come of it: the endpoint has to stay open.
    pub fn is_open(&self) -> bool {
        matches!(
            self.view.state,
            PairingState::Waiting | PairingState::Confirm
        )
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// A device that knew the code, waiting to be let in.
struct Guest {
    id: u64,
    tx: SendStream,
    rx: RecvStream,
    hello: PairHello,
    choice: oneshot::Receiver<bool>,
}

/// What is in the code.
struct Code {
    node: EndpointId,
    device: DeviceId,
    secret: Secret,
    addrs: Vec<SocketAddr>,
}

impl Code {
    fn encode(&self) -> String {
        let mut b = Zeroizing::new(Vec::with_capacity(256));
        b.extend_from_slice(self.node.as_bytes());
        b.extend_from_slice(&self.device.0);
        b.extend_from_slice(&*self.secret);
        for a in &self.addrs {
            match a.ip() {
                IpAddr::V4(ip) => {
                    b.push(4);
                    b.extend_from_slice(&ip.octets());
                }
                IpAddr::V6(ip) => {
                    b.push(6);
                    b.extend_from_slice(&ip.octets());
                }
            }
            b.extend_from_slice(&a.port().to_be_bytes());
        }
        // Finds typing and copying mistakes; no security in it.
        let sum = blake3::hash(&b);
        b.extend_from_slice(&sum.as_bytes()[..4]);
        format!("{PREFIX}{}", B64.encode(&*b))
    }

    fn decode(text: &str) -> Result<Self, MeshError> {
        let bad = || {
            MeshError::Input(
                "this is not a complete pairing code; copy all of it, it starts with ndm-pair-1:"
                    .into(),
            )
        };
        let body = text.trim().strip_prefix(PREFIX).ok_or_else(bad)?;
        let b = Zeroizing::new(B64.decode(body).map_err(|_| bad())?);
        let (b, sum) = b.split_last_chunk::<4>().ok_or_else(bad)?;
        if blake3::hash(b).as_bytes()[..4] != *sum {
            return Err(bad());
        }
        let (node, rest) = b.split_first_chunk::<32>().ok_or_else(bad)?;
        let (device, rest) = rest.split_first_chunk::<16>().ok_or_else(bad)?;
        let (secret, mut rest) = rest.split_first_chunk::<32>().ok_or_else(bad)?;
        let mut addrs = Vec::new();
        while let Some((&family, r)) = rest.split_first() {
            let (ip, r): (IpAddr, _) = match family {
                4 => {
                    let (o, r) = r.split_first_chunk::<4>().ok_or_else(bad)?;
                    (Ipv4Addr::from(*o).into(), r)
                }
                6 => {
                    let (o, r) = r.split_first_chunk::<16>().ok_or_else(bad)?;
                    (Ipv6Addr::from(*o).into(), r)
                }
                _ => return Err(bad()),
            };
            let (port, r) = r.split_first_chunk::<2>().ok_or_else(bad)?;
            addrs.push(SocketAddr::new(ip, u16::from_be_bytes(*port)));
            rest = r;
        }
        Ok(Self {
            node: EndpointId::from_bytes(node).map_err(|_| bad())?,
            device: DeviceId(*device),
            secret: Zeroizing::new(*secret),
            addrs,
        })
    }
}

/// Who speaks: mixed into MACs and signatures, so neither side's words can be sent back.
#[derive(Clone, Copy)]
enum Party {
    Joining,
    Existing,
}

impl Party {
    fn context(self) -> &'static str {
        match self {
            Party::Joining => "NDM-PAIR-JOIN-V1",
            Party::Existing => "NDM-PAIR-OFFER-V1",
        }
    }

    fn mac(
        self,
        secret: &Secret,
        conn: &Connection,
        hello: &str,
    ) -> Result<blake3::Hash, MeshError> {
        let key = blake3::derive_key("NDM mesh v1 pairing mac", &**secret);
        let mut h = blake3::Hasher::new_keyed(&key);
        h.update(self.context().as_bytes());
        h.update(&binding(conn)?);
        h.update(hello.as_bytes());
        Ok(h.finalize())
    }

    /// Introduce `me` on this connection.
    async fn say(
        self,
        tx: &mut SendStream,
        conn: &Connection,
        secret: &Secret,
        me: &Identity,
        name: &str,
        addrs: Vec<String>,
    ) -> Result<String, MeshError> {
        let hello = serde_json::to_string(&PairHello {
            v: wire::V,
            keys: me.public().clone(),
            name: name.to_owned(),
            nonce: hex::encode(crate::random::<32>()?),
            addrs,
        })?;
        let mut signed = binding(conn)?.to_vec();
        signed.extend_from_slice(hello.as_bytes());
        let msg = SignedPairHello {
            mac: self.mac(secret, conn, &hello)?.to_hex().to_string(),
            sig: me.sign(self.context(), &signed)?,
            hello,
        };
        send(tx, &msg).await?;
        Ok(msg.hello)
    }

    /// Check the other side's introduction.
    fn check(
        self,
        conn: &Connection,
        secret: &Secret,
        said: &SignedPairHello,
    ) -> Result<PairHello, MeshError> {
        let mac =
            blake3::Hash::from_hex(&said.mac).map_err(|_| MeshError::Protocol("bad mac".into()))?;
        // `blake3::Hash` compares in constant time.
        if mac != self.mac(secret, conn, &said.hello)? {
            return Err(MeshError::Crypto(
                "the other device does not know the code".into(),
            ));
        }
        let hello: PairHello = serde_json::from_str(&said.hello)?;
        if hello.v != wire::V {
            return Err(MeshError::Protocol(
                "it speaks another version; update NDM on both devices".into(),
            ));
        }
        if hello.keys.node()? != conn.remote_id() {
            return Err(MeshError::Crypto(
                "the keys are not this connection's".into(),
            ));
        }
        let mut signed = binding(conn)?.to_vec();
        signed.extend_from_slice(said.hello.as_bytes());
        hello.keys.verify(self.context(), &signed, &said.sig)?;
        Ok(hello)
    }
}

/// The six digits both sides show.
fn digits(
    conn: &Connection,
    secret: &Secret,
    joining: &str,
    existing: &str,
) -> Result<String, MeshError> {
    let mut h = blake3::Hasher::new_derive_key("NDM mesh v1 pairing digits");
    h.update(&**secret);
    h.update(&binding(conn)?);
    h.update(blake3::hash(joining.as_bytes()).as_bytes());
    h.update(blake3::hash(existing.as_bytes()).as_bytes());
    let mut n = [0u8; 8];
    n.copy_from_slice(&h.finalize().as_bytes()[..8]);
    let n = u64::from_le_bytes(n) % 1_000_000;
    Ok(format!("{:03} {:03}", n / 1000, n % 1000))
}

/// What to call this device when nobody said.
fn host_name() -> String {
    let from_env = ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .find_map(|v| std::env::var(v).ok());
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or(from_env)
        .and_then(|n| clean_name(&n).ok())
        .unwrap_or_else(|| "this device".into())
}

impl Mesh {
    /// Let one new device in: returns the code it needs. An earlier code stops working.
    /// Follow [`Mesh::pairing`], and answer with [`Mesh::answer_pairing`] once it shows digits.
    pub async fn start_pairing(&self, how: StartPairing) -> Result<PairingView, MeshError> {
        let inner = &self.inner;
        let role = how.role.unwrap_or(Role::Member);
        let own_name = how
            .name
            .map_or_else(|| Ok(host_name()), |n| clean_name(&n))?;
        {
            let st = lock(&inner.state);
            let me = st.me.as_ref().map(|m| m.id());
            if let Some(d) = me.and_then(|id| st.device(id)) {
                if d.removed {
                    return Err(MeshError::Removed);
                }
                if d.role != Role::Admin {
                    return Err(MeshError::Refused(
                        "only a device with the role admin can let others in".into(),
                    ));
                }
            }
        }
        let me = inner.identity()?;
        let secret: Secret = Zeroizing::new(crate::random()?);
        let stop = self.inner.stopping.child_token();
        let expires = Instant::now() + inner.cfg.pairing_ttl;
        let ttl_ms = i64::try_from(inner.cfg.pairing_ttl.as_millis()).unwrap_or(i64::MAX);
        let id = u64::from_le_bytes(crate::random()?);
        *lock(&inner.pairing) = Some(Pairing {
            id,
            view: PairingView {
                state: PairingState::Waiting,
                offering: true,
                code: None,
                expires_at_ms: now_ms().saturating_add(ttl_ms),
                confirmation: None,
                peer: None,
                error: None,
            },
            secret: Some(secret.clone()),
            expires,
            role,
            own_name,
            decide: None,
            stop: stop.clone(),
        });
        let node = match inner.open_node().await {
            Ok(n) => n,
            Err(e) => {
                *lock(&inner.pairing) = None;
                return Err(e);
            }
        };
        let code = Code {
            node: node.endpoint.id(),
            device: me.id(),
            secret,
            addrs: inner.own_addrs(&node).await,
        }
        .encode();
        let view = {
            let mut p = lock(&inner.pairing);
            let p = p.as_mut().ok_or_else(stopped)?;
            p.view.code = Some(code);
            p.view.clone()
        };
        let inner = Arc::clone(inner);
        tokio::spawn(async move {
            tokio::select! {
                () = stop.cancelled() => {}
                () = tokio::time::sleep_until(expires) => {
                    // Only if nobody has used it: a person may be comparing digits.
                    let unused = lock(&inner.pairing)
                        .as_ref()
                        .is_some_and(|p| p.secret.is_some());
                    if unused {
                        inner.pairing_failed(id, "the code has expired; nobody used it");
                    }
                }
            }
        });
        Ok(view)
    }

    /// The pairing going on (or how the last one ended).
    pub fn pairing(&self) -> Option<PairingView> {
        lock(&self.inner.pairing).as_ref().map(|p| p.view.clone())
    }

    /// The person's verdict on the digits.
    pub fn answer_pairing(&self, approve: bool) -> Result<(), MeshError> {
        lock(&self.inner.pairing)
            .as_mut()
            .and_then(|p| p.decide.take())
            .and_then(|d| d.send(approve).ok())
            .ok_or_else(|| MeshError::Input("there is nothing to confirm".into()))
    }

    /// Give up a pairing. The code stops working.
    pub async fn stop_pairing(&self) {
        let _ = lock(&self.inner.pairing).take();
        self.inner.settle().await;
    }

    /// Join the group of the device that shows `code`. Returns at once; follow
    /// [`Mesh::pairing`].
    pub async fn join(&self, how: JoinDevices) -> Result<PairingView, MeshError> {
        let inner = &self.inner;
        let code = Code::decode(&how.code)?;
        let name = how
            .name
            .map_or_else(|| Ok(host_name()), |n| clean_name(&n))?;
        {
            let st = lock(&inner.state);
            if st.is_paired() {
                return Err(MeshError::Refused(
                    "this device is in a group already; `ndm devices leave` takes it out".into(),
                ));
            }
            let me = st.me.as_ref().map(|m| m.id());
            if me.and_then(|id| st.device(id)).is_some_and(|d| d.removed) {
                return Err(MeshError::Removed);
            }
        }
        let me = inner.identity()?;
        let stop = self.inner.stopping.child_token();
        let view = PairingView {
            state: PairingState::Waiting,
            offering: false,
            code: None,
            expires_at_ms: now_ms() + 2 * 60_000,
            confirmation: None,
            peer: None,
            error: None,
        };
        let id = u64::from_le_bytes(crate::random()?);
        *lock(&inner.pairing) = Some(Pairing {
            id,
            view: view.clone(),
            secret: None,
            expires: Instant::now(),
            role: Role::Member,
            own_name: name,
            decide: None,
            stop: stop.clone(),
        });
        let inner = Arc::clone(inner);
        tokio::spawn(async move {
            let done = tokio::select! {
                () = stop.cancelled() => return,
                r = inner.join_group(id, &me, &code) => r,
            };
            match done {
                Ok(()) => {
                    inner.pairing_view(id, |v| v.state = PairingState::Done);
                    inner.group_changed();
                }
                Err(e) => inner.pairing_failed(id, &e.to_string()),
            }
        });
        Ok(view)
    }
}

fn stopped() -> MeshError {
    MeshError::Input("the pairing was stopped".into())
}

impl Inner {
    /// This device's keys; made, and written to disk, when first needed.
    fn identity(&self) -> Result<Arc<Identity>, MeshError> {
        let mut st = lock(&self.state);
        if let Some(me) = &st.me {
            return Ok(Arc::clone(me));
        }
        if st.group.is_some() {
            return Err(MeshError::Crypto(
                "this device's keys are missing; `ndm devices leave` starts over".into(),
            ));
        }
        // Not over keys that are there but could not be read.
        if self.cfg.identity_file.exists() {
            return Err(MeshError::Crypto(format!(
                "{} cannot be used",
                self.cfg.identity_file.display()
            )));
        }
        let me = Arc::new(Identity::generate()?);
        me.save(&self.cfg.identity_file, self.cfg.seal.as_deref())?;
        st.me = Some(Arc::clone(&me));
        Ok(me)
    }

    fn pairing_view(&self, id: u64, change: impl FnOnce(&mut PairingView)) {
        if let Some(p) = lock(&self.pairing).as_mut().filter(|p| p.id == id) {
            change(&mut p.view);
        }
        self.bump();
    }

    fn pairing_failed(self: &Arc<Self>, id: u64, why: &str) {
        if let Some(p) = lock(&self.pairing)
            .as_mut()
            .filter(|p| p.id == id && p.is_open())
        {
            p.view.state = PairingState::Failed;
            p.view.error = Some(why.to_owned());
            p.view.code = None;
            p.secret = None;
            p.decide = None;
        }
        self.bump();
        let this = Arc::clone(self);
        tokio::spawn(async move { this.settle().await });
    }

    // ---------------------------------------------------------- existing device

    /// Someone dialled the pairing protocol.
    pub async fn answer_pairing_call(
        self: Arc<Self>,
        conn: Connection,
        slot: OwnedSemaphorePermit,
    ) {
        let started = tokio::time::timeout(HANDSHAKE, self.meet(&conn)).await;
        let guest = match started {
            Ok(Ok(x)) => x,
            // Not our guest: the code stays good for the one it is meant for.
            Ok(Err(e)) => {
                self.audit_stranger(&conn, "pair", &e.to_string());
                conn.close(close::NOT_PAIRED.into(), b"no pairing");
                return;
            }
            Err(_) => {
                conn.close(close::BAD.into(), b"too slow");
                return;
            }
        };
        // From here it waits for a person: that must not use up a slot.
        drop(slot);
        let id = guest.id;
        if let Err(e) = self.decide(&conn, guest).await {
            self.pairing_failed(id, &e.to_string());
        }
    }

    /// The two introductions. Uses up the secret.
    async fn meet(self: &Arc<Self>, conn: &Connection) -> Result<Guest, MeshError> {
        let no = || MeshError::Refused("no pairing is going on, or its code was used".into());
        let me = lock(&self.state).me.clone().ok_or_else(no)?;
        let (mut tx, mut rx) = conn.accept_bi().await.map_err(|e| session::lost(&e))?;
        let said: SignedPairHello = recv(&mut rx, SMALL).await?;
        let (id, secret, name) = {
            let p = lock(&self.pairing);
            let p = p.as_ref().filter(|p| p.expires > Instant::now());
            let p = p.ok_or_else(no)?;
            (p.id, p.secret.clone().ok_or_else(no)?, p.own_name.clone())
        };
        let hello = Party::Joining.check(conn, &secret, &said)?;
        let peer = clean_name(&hello.name)?;
        // From here on nobody else can use the code: whoever takes it out has it.
        let (yes, choice) = oneshot::channel();
        {
            let mut p = lock(&self.pairing);
            let p = p.as_mut().filter(|p| p.id == id).ok_or_else(no)?;
            p.secret.take().ok_or_else(no)?;
            p.view.code = None;
        }
        let name = {
            let st = lock(&self.state);
            st.device(me.id()).map_or(name, |d| d.name.clone())
        };
        let mine = Party::Existing
            .say(&mut tx, conn, &secret, &me, &name, Vec::new())
            .await
            .inspect_err(|e| self.pairing_failed(id, &e.to_string()))?;
        let digits = digits(conn, &secret, &said.hello, &mine)?;
        {
            let mut p = lock(&self.pairing);
            let p = p.as_mut().filter(|p| p.id == id).ok_or_else(no)?;
            p.decide = Some(yes);
            p.view.state = PairingState::Confirm;
            p.view.confirmation = Some(digits);
            p.view.peer = Some(peer);
        }
        self.bump();
        Ok(Guest {
            id,
            tx,
            rx,
            hello,
            choice,
        })
    }

    /// Wait for the person, then sign the new device in and hand it the log.
    async fn decide(self: &Arc<Self>, conn: &Connection, guest: Guest) -> Result<(), MeshError> {
        let Guest {
            id,
            mut tx,
            mut rx,
            hello,
            choice,
        } = guest;
        let approved = tokio::select! {
            r = tokio::time::timeout(DECIDE, choice) => match r {
                Ok(Ok(yes)) => yes,
                // The pairing was replaced or stopped.
                Ok(Err(_)) => false,
                Err(_) => {
                    conn.close(close::NOT_PAIRED.into(), b"not approved in time");
                    return Err(MeshError::Input("nobody approved in time".into()));
                }
            },
            e = conn.closed() => return Err(session::lost(&e)),
        };
        if !approved {
            let reason = "it was not approved on the other device".to_owned();
            let _ = send(&mut tx, &PairVerdict::Refused { reason }).await;
            let _ = tx.finish();
            let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
            return Err(MeshError::Input("not approved".into()));
        }
        let entries = match self.sign_in(id, &hello) {
            Ok(e) => e,
            Err(e) => {
                let reason = e.to_string();
                let _ = send(&mut tx, &PairVerdict::Refused { reason }).await;
                return Err(e);
            }
        };
        self.remember(hello.keys.id(), conn)?;
        self.remember_addrs(hello.keys.id(), hello.addrs)?;
        send(&mut tx, &PairVerdict::Accepted { entries }).await?;
        let done = tokio::time::timeout(HANDSHAKE, recv::<Answer>(&mut rx, SMALL)).await;
        if !matches!(done, Ok(Ok(Answer::Ok(_)))) {
            return Err(MeshError::Network(
                "the other device vanished before it could save; if it does not show up, remove it here and pair again".into(),
            ));
        }
        self.pairing_view(id, |v| v.state = PairingState::Done);
        self.group_changed();
        Ok(())
    }

    /// Put the new device into the group (made now if there is none). Returns the log.
    fn sign_in(&self, id: u64, hello: &PairHello) -> Result<Vec<SignedEntry>, MeshError> {
        let (role, own_name) = {
            let p = lock(&self.pairing);
            let p = p.as_ref().filter(|p| p.id == id).ok_or_else(stopped)?;
            (p.role, p.own_name.clone())
        };
        let mut st = lock(&self.state);
        let me = st.me.clone().ok_or(MeshError::NoGroup)?;
        let mut new = Vec::new();
        if st.group.is_none() {
            let g = GroupLog::create(&me, &own_name)?;
            new.extend(g.hashes().into_iter().zip(g.missing_from(&[])));
            st.group = Some(g);
        }
        let group = st.group.as_mut().ok_or(MeshError::NoGroup)?;
        match group.members().get(&hello.keys.id()) {
            Some(d) if d.removed => {
                return Err(MeshError::Refused(
                    "that device was removed from the group; run `ndm devices leave` on it, then pair again".into(),
                ));
            }
            // Its last pairing broke off at the end: it only lacks the log.
            Some(_) => {}
            None => {
                let name = free_name(group, &clean_name(&hello.name)?);
                new.push(group.add(&me, hello.keys.clone(), &name, role)?);
            }
        }
        let entries = group.missing_from(&[]);
        st.commit(&self.store, &new)?;
        Ok(entries)
    }

    // --------------------------------------------------------------- new device

    async fn join_group(
        self: &Arc<Self>,
        id: u64,
        me: &Arc<Identity>,
        code: &Code,
    ) -> Result<(), MeshError> {
        let node = self.open_node().await?;
        if code.node == node.endpoint.id() {
            return Err(MeshError::Input("this is this device's own code".into()));
        }
        let mut addr = EndpointAddr::new(code.node);
        for a in &code.addrs {
            addr = addr.with_ip_addr(*a);
        }
        let gone = "the other device cannot be reached; both must be on the same network, and the code must be fresh";
        let conn = tokio::time::timeout(HANDSHAKE, node.endpoint.connect(addr, PAIR_ALPN))
            .await
            .map_err(|_| MeshError::Network(gone.into()))?
            .map_err(|e| MeshError::Network(format!("{gone} ({e})")))?;
        let r = self
            .join_over(id, me, code, &conn, self.own_addrs(&node).await)
            .await;
        // Why the other side hung up says more than the broken read.
        let r = r.map_err(|e| match conn.close_reason().map(|r| session::lost(&r)) {
            Some(MeshError::NotPaired) => MeshError::Refused(
                "the other device did not accept: the code was used, has expired, or nobody approved in time".into(),
            ),
            _ => e,
        });
        conn.close(close::BYE.into(), b"done");
        r
    }

    async fn join_over(
        self: &Arc<Self>,
        id: u64,
        me: &Arc<Identity>,
        code: &Code,
        conn: &Connection,
        addrs: Vec<SocketAddr>,
    ) -> Result<(), MeshError> {
        let name = {
            let p = lock(&self.pairing);
            p.as_ref().ok_or_else(stopped)?.own_name.clone()
        };
        let (mut tx, mut rx) = conn.open_bi().await.map_err(|e| session::lost(&e))?;
        let addrs = addrs.iter().map(ToString::to_string).collect();
        let mine = Party::Joining
            .say(&mut tx, conn, &code.secret, me, &name, addrs)
            .await?;
        let said: SignedPairHello = tokio::time::timeout(HANDSHAKE, recv(&mut rx, SMALL))
            .await
            .map_err(|_| MeshError::Network("no answer".into()))??;
        let hello = Party::Existing.check(conn, &code.secret, &said)?;
        if hello.keys.id() != code.device {
            return Err(MeshError::Crypto(
                "the other device's keys are not the ones in the code".into(),
            ));
        }
        let digits = digits(conn, &code.secret, &mine, &said.hello)?;
        self.pairing_view(id, |v| {
            v.state = PairingState::Confirm;
            v.confirmation = Some(digits);
            v.peer = clean_name(&hello.name).ok();
        });
        let limit = DECIDE + HANDSHAKE;
        // Long, but from the device in the code.
        let verdict = tokio::time::timeout(limit, recv(&mut rx, wire::LARGE))
            .await
            .map_err(|_| MeshError::Network("nobody approved in time".into()))??;
        let entries = match verdict {
            PairVerdict::Accepted { entries } => entries,
            PairVerdict::Refused { reason } => return Err(MeshError::Refused(reason)),
        };
        let group = GroupLog::from_entries(entries)?
            .ok_or_else(|| MeshError::Protocol("an empty group".into()))?;
        // The group really is that device's, and we really are in it.
        let is_in = |id| group.members().get(&id).filter(|d| !d.removed);
        let host = is_in(hello.keys.id()).filter(|d| d.role == Role::Admin && d.keys == hello.keys);
        let own = is_in(me.id()).filter(|d| d.keys == *me.public());
        if host.is_none() || own.is_none() {
            return Err(MeshError::Protocol("a group without the two of us".into()));
        }
        {
            let mut st = lock(&self.state);
            self.store.clear_group()?;
            let all: Vec<_> = group
                .hashes()
                .into_iter()
                .zip(group.missing_from(&[]))
                .collect();
            persist(&self.store, &all)?;
            st.group = Some(group);
        }
        self.remember(hello.keys.id(), conn)?;
        let known = code.addrs.iter().map(ToString::to_string).collect();
        self.remember_addrs(hello.keys.id(), known)?;
        send(&mut tx, &Answer::Ok(Value::Null)).await?;
        let _ = tx.finish();
        // Let it arrive before the connection is closed.
        let _ = tokio::time::timeout(Duration::from_secs(5), tx.stopped()).await;
        Ok(())
    }
}

/// `name`, or `name 2`, ... if a device is called that already.
fn free_name(group: &GroupLog, name: &str) -> String {
    let taken = |n: &str| {
        group
            .members()
            .values()
            .any(|d| !d.removed && d.name.to_lowercase() == n.to_lowercase())
    };
    if !taken(name) {
        return name.to_owned();
    }
    // Room for the number.
    let mut name = name;
    while name.len() > 56 {
        let last = name.char_indices().last().map_or(0, |(i, _)| i);
        name = name[..last].trim_end();
    }
    (2..)
        .map(|i| format!("{name} {i}"))
        .find(|n| !taken(n))
        .unwrap_or_else(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip_and_mistakes_are_found() {
        let me = Identity::generate().expect("keys");
        let c = Code {
            node: me.public().node().expect("node"),
            device: me.id(),
            secret: Zeroizing::new([7; 32]),
            addrs: vec![
                "192.168.1.5:4000".parse().expect("v4"),
                "[fd00::1]:4001".parse().expect("v6"),
            ],
        };
        let text = c.encode();
        let d = Code::decode(&format!("  {text}\n")).expect("decode");
        assert_eq!((d.node, d.device, d.addrs), (c.node, c.device, c.addrs));
        assert_eq!(*d.secret, [7; 32]);
        assert!(
            text.len() < 200,
            "{} characters: too much for a QR code",
            text.len()
        );
        for bad in [
            "",
            "ndm-pair-1:",
            "ndm-pair-2:AAAA",
            &text[..text.len() - 1],
        ] {
            assert!(Code::decode(bad).is_err(), "{bad}");
        }
        let mut b = text.into_bytes();
        b[40] = if b[40] == b'A' { b'B' } else { b'A' };
        assert!(Code::decode(&String::from_utf8(b).expect("text")).is_err());
    }
}
