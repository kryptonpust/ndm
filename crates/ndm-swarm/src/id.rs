//! Names and keys of devices, swarms and internet connections.

use std::fmt;
use std::net::IpAddr;

use serde::{Serialize, Serializer};

macro_rules! hex_id {
    ($name:ident) => {
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&hex::encode(self.0))
            }
        }
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), hex::encode(&self.0[..4]))
            }
        }
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(self)
            }
        }
    };
}

/// A device, by the name the transport gives it (`ndm_mesh::DeviceId` has the same bytes).
/// It says nothing about keys: see [`Identity`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(pub [u8; 16]);
hex_id!(DeviceId);

/// This device's identity in the group. The keys stay with whoever implements it (the
/// mesh); the swarm only asks for short-lived Ed25519 signatures.
///
/// `context` says what a signature is for; one made for another context must not verify.
/// The calls are made from several threads and must not wait for the network.
pub trait Identity: Send + Sync + 'static {
    /// This device.
    fn id(&self) -> DeviceId;

    /// Sign with this device's key. `None` if it is in no group (any more).
    fn sign(&self, context: &str, message: &[u8]) -> Option<[u8; 64]>;

    /// Whether `device`, which may be this one, is a member of the group now and signed
    /// this.
    fn verify(&self, device: DeviceId, context: &str, message: &[u8], sig: &[u8; 64]) -> bool;

    /// Whether another device is a member of the group now. Never asked about this one.
    fn is_member(&self, device: DeviceId) -> bool;
}

/// One cooperative download: a hash of its manifest.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SwarmId(pub [u8; 32]);
hex_id!(SwarmId);

/// Fingerprint of an internet connection. Devices with the same one share a line, so
/// only one of them fetches from the source.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LaneId(pub [u8; 16]);
hex_id!(LaneId);

impl LaneId {
    /// The fingerprint of a public address. `salt` must be the same on all devices of
    /// a group and secret to it: without one, an IPv4 address is easily guessed back.
    ///
    /// Every device should use its IPv4 address when it has one, because the two
    /// families give different fingerprints. Of an IPv6 address the /64 network counts,
    /// which the devices of one home share.
    pub fn from_public_ip(ip: IpAddr, salt: &[u8; 32]) -> Self {
        let mut h = blake3::Hasher::new_keyed(salt);
        match ip.to_canonical() {
            IpAddr::V4(a) => h.update(b"4").update(&a.octets()),
            IpAddr::V6(a) => h.update(b"6").update(&a.octets()[..8]),
        };
        let mut out = [0; 16];
        out.copy_from_slice(&h.finalize().as_bytes()[..16]);
        Self(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_follow_the_line() {
        let ip = |s: &str| LaneId::from_public_ip(s.parse().expect("ip"), &[7; 32]);
        assert_eq!(ip("203.0.113.9"), ip("::ffff:203.0.113.9"));
        assert_ne!(ip("203.0.113.9"), ip("203.0.113.10"));
        assert_eq!(ip("2001:db8:1:2::5"), ip("2001:db8:1:2:9::1"));
        assert_ne!(ip("2001:db8:1:2::5"), ip("2001:db8:1:3::5"));
        let other = LaneId::from_public_ip("203.0.113.9".parse().expect("ip"), &[8; 32]);
        assert_ne!(ip("203.0.113.9"), other);
    }
}
