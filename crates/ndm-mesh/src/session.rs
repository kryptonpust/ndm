//! A connection between two devices: the QUIC endpoint that only speaks post-quantum key
//! exchange, the proof of identity on top of TLS, and what makes a repeated request useless.
//!
//! What a connection has to pass, in this order:
//!
//! 1. TLS 1.3 with X25519MLKEM768. It is the only group offered or accepted, so there is
//!    nothing to fall back to. TLS also proves the Ed25519 key of both sides (raw public keys).
//! 2. The dialling device must be a member by that key, before anything is answered.
//! 3. Both sides sign a value only this TLS session can produce (RFC 5705 exporter) together
//!    with both hellos, with Ed25519 *and* ML-DSA-65.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::endpoint::{
    Connection, ConnectionError, Endpoint, NetReportConfig, PortmapperConfig, QuicTransportConfig,
    RecvStream, SendStream, VarInt, presets,
};
use iroh::{RelayMode, RelayUrl, SecretKey};
use rustls::crypto::{CryptoProvider, aws_lc_rs};

use crate::identity::{DeviceId, DeviceKeys, Hybrid, Identity};
use crate::wire::{Call, Request};
use crate::{MeshError, MeshNet, lock, wire};

/// Protocol names (ALPN). Pairing is a protocol of its own.
pub(crate) const ALPN: &[u8] = b"ndm-mesh/1";
pub(crate) const PAIR_ALPN: &[u8] = b"ndm-pair/1";

const DIAL_CONTEXT: &str = "NDM-MESH-AUTH-DIAL-V1";
const ANSWER_CONTEXT: &str = "NDM-MESH-AUTH-ANSWER-V1";
const BINDING_LABEL: &[u8] = b"EXPORTER-NDM-MESH-AUTH-V1";
const SESSION_LABEL: &[u8] = b"EXPORTER-NDM-MESH-SESSION-V1";

/// Streams one connection may have open towards us.
const MAX_STREAMS: u32 = 64;
/// Bytes a device may have on the way to us, all streams together: enough for a fast line
/// with a long way round, and a bound on what one can make us hold.
const RECEIVE_WINDOW: u32 = 16 << 20;
/// Sequence numbers remembered per connection; older ones are refused unseen.
const WINDOW: usize = 1024;

/// Reasons given when closing a connection.
pub(crate) mod close {
    pub const BYE: u32 = 0;
    pub const NOT_PAIRED: u32 = 1;
    pub const REMOVED: u32 = 2;
    pub const BUSY: u32 = 3;
    pub const BAD: u32 = 4;
}

/// TLS with X25519MLKEM768 and nothing else.
pub(crate) fn pq_only() -> CryptoProvider {
    CryptoProvider {
        kx_groups: vec![aws_lc_rs::kx_group::X25519MLKEM768],
        ..aws_lc_rs::default_provider()
    }
}

/// Open the endpoint. No default relay, no DNS or other lookup service, no port mapping on
/// the router: it talks to the addresses it is given, and to `relay` if the person set one.
pub(crate) async fn bind(
    key: SecretKey,
    net: MeshNet,
    port: u16,
    relay: Option<RelayUrl>,
    provider: CryptoProvider,
) -> Result<Endpoint, MeshError> {
    let quic = QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(VarInt::from_u32(MAX_STREAMS))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .receive_window(VarInt::from_u32(RECEIVE_WINDOW))
        .keep_alive_interval(Duration::from_secs(10))
        .max_idle_timeout(Some(
            Duration::from_secs(30)
                .try_into()
                .map_err(|_| MeshError::Protocol("idle timeout".into()))?,
        ))
        .build();
    let failed = |e: &dyn std::fmt::Display| MeshError::Network(e.to_string());
    let mut b = Endpoint::builder(presets::Empty)
        .crypto_provider(Arc::new(provider))
        .secret_key(key)
        .alpns(vec![ALPN.to_vec(), PAIR_ALPN.to_vec()])
        .transport_config(quic)
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(NetReportConfig::minimal())
        .relay_mode(relay.map_or(RelayMode::Disabled, |r| RelayMode::custom([r])))
        .clear_ip_transports();
    let addrs: &[SocketAddr] = match net {
        MeshNet::Loopback => &[SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)],
        MeshNet::Lan | MeshNet::Off => &[
            SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port),
            SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), port),
        ],
    };
    for a in addrs {
        // A computer without IPv6 still has a mesh.
        let opts = iroh::endpoint::BindOpts::default().set_is_required(a.is_ipv4());
        b = b.bind_addr_with_opts(*a, opts).map_err(|e| failed(&e))?;
    }
    b.bind().await.map_err(|e| failed(&e))
}

fn export(conn: &Connection, label: &[u8]) -> Result<[u8; 32], MeshError> {
    let mut out = [0u8; 32];
    conn.export_keying_material(&mut out, label, b"")
        .map_err(|_| MeshError::Crypto("no channel binding".into()))?;
    Ok(out)
}

/// The value that ties a signature to this TLS session.
pub(crate) fn binding(conn: &Connection) -> Result<[u8; 32], MeshError> {
    export(conn, BINDING_LABEL)
}

/// Which side of the handshake signs.
#[derive(Clone, Copy)]
pub(crate) enum Side {
    Dial,
    Answer,
}

fn transcript(conn: &Connection, dialled: &str, answered: &str) -> Result<Vec<u8>, MeshError> {
    let mut m = binding(conn)?.to_vec();
    m.extend_from_slice(blake3::hash(dialled.as_bytes()).as_bytes());
    m.extend_from_slice(blake3::hash(answered.as_bytes()).as_bytes());
    Ok(m)
}

impl Side {
    fn context(self) -> &'static str {
        match self {
            Side::Dial => DIAL_CONTEXT,
            Side::Answer => ANSWER_CONTEXT,
        }
    }

    pub fn prove(
        self,
        me: &Identity,
        conn: &Connection,
        dialled: &str,
        answered: &str,
    ) -> Result<Hybrid, MeshError> {
        me.sign(self.context(), &transcript(conn, dialled, answered)?)
    }

    pub fn check(
        self,
        them: &DeviceKeys,
        conn: &Connection,
        dialled: &str,
        answered: &str,
        sig: &Hybrid,
    ) -> Result<(), MeshError> {
        them.verify(self.context(), &transcript(conn, dialled, answered)?, sig)
    }
}

/// Sequence numbers seen on a connection.
#[derive(Default)]
struct Window {
    seen: BTreeSet<u64>,
    /// Everything up to here is refused.
    floor: u64,
}

impl Window {
    fn accept(&mut self, seq: u64) -> bool {
        if seq <= self.floor || !self.seen.insert(seq) {
            return false;
        }
        if self.seen.len() > WINDOW
            && let Some(old) = self.seen.pop_first()
        {
            self.floor = old;
        }
        true
    }
}

/// A connection to a device that has proved who it is.
pub(crate) struct PeerConn {
    pub conn: Connection,
    pub device: DeviceId,
    session: String,
    next: AtomicU64,
    seen: Mutex<Window>,
}

impl PeerConn {
    pub fn new(conn: Connection, device: DeviceId) -> Result<Self, MeshError> {
        let session = hex::encode(&export(&conn, SESSION_LABEL)?[..16]);
        Ok(Self {
            conn,
            device,
            session,
            next: AtomicU64::new(1),
            seen: Mutex::default(),
        })
    }

    pub fn is_open(&self) -> bool {
        self.conn.close_reason().is_none()
    }

    pub fn close(&self, code: u32, why: &str) {
        self.conn.close(VarInt::from_u32(code), why.as_bytes());
    }

    /// The next request on this connection.
    pub fn request(&self, call: Call) -> Request {
        Request {
            v: wire::V,
            session: self.session.clone(),
            seq: self.next.fetch_add(1, Ordering::Relaxed),
            call,
        }
    }

    /// Whether a request belongs to this connection and is new.
    pub fn is_fresh(&self, r: &Request) -> bool {
        r.session == self.session && lock(&self.seen).accept(r.seq)
    }

    pub async fn open(&self, call: Call) -> Result<(SendStream, RecvStream), MeshError> {
        let (mut tx, rx) = self.conn.open_bi().await.map_err(|e| lost(&e))?;
        wire::send(&mut tx, &self.request(call)).await?;
        Ok((tx, rx))
    }
}

/// What a lost connection means for the person.
pub(crate) fn lost(e: &ConnectionError) -> MeshError {
    if let ConnectionError::ApplicationClosed(c) = e {
        let code = c.error_code.into_inner();
        if code == u64::from(close::REMOVED) {
            return MeshError::Removed;
        }
        if code == u64::from(close::NOT_PAIRED) {
            return MeshError::NotPaired;
        }
        if code == u64::from(close::BUSY) {
            return MeshError::Network("the other device is busy; try again later".into());
        }
    }
    MeshError::Network(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_counts_once() {
        let mut w = Window::default();
        assert!(
            w.accept(1) && w.accept(3) && w.accept(2),
            "order may differ"
        );
        assert!(!w.accept(3) && !w.accept(1) && !w.accept(0));
        for n in 4..4000 {
            assert!(w.accept(n));
            assert!(!w.accept(n));
        }
        assert!(!w.accept(5), "long forgotten, still refused");
        assert_eq!(w.seen.len(), WINDOW);
    }

    #[test]
    fn only_the_hybrid_group_is_offered() {
        let p = pq_only();
        let names: Vec<_> = p.kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(names, [rustls::NamedGroup::X25519MLKEM768]);
    }
}
