//! Who a device is: two independent keys, Ed25519 (which is also its iroh node key) and
//! ML-DSA-65. The primitives are wired together in `ndm-publisher`; nothing is implemented here.
//!
//! The keys are kept as two 32-byte seeds in one file readable by its owner only. They are
//! not wrapped by a TPM or a key store.

use std::fmt;
use std::path::Path;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ed25519_dalek::Signer as _;
use iroh::EndpointId;
use ndm_publisher::{ALG_ED25519, ALG_ML_DSA_65, PublicKeys, SigningKeys};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::MeshError;

/// Version of the key and signature formats.
const V: u32 = 1;

/// Fingerprint of a device's two public keys. Written `d1-` and 32 hex digits.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(pub(crate) [u8; 16]);

impl DeviceId {
    /// The fingerprint itself.
    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// From [`Self::as_bytes`].
    pub fn from_bytes(b: [u8; 16]) -> Self {
        Self(b)
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "d1-{}", hex::encode(self.0))
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for DeviceId {
    type Err = MeshError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut raw = [0u8; 16];
        s.strip_prefix("d1-")
            .and_then(|h| hex::decode_to_slice(h, &mut raw).ok())
            .ok_or_else(|| MeshError::Protocol(format!("{s:?} is not a device id")))?;
        Ok(Self(raw))
    }
}

impl Serialize for DeviceId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for DeviceId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// A key or a signature with the name of its algorithm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Tagged {
    alg: String,
    /// base64url.
    b: String,
}

/// The two halves of a key or signature on the wire. Exactly the two algorithms of version 1
/// in this order; anything else is refused, so a half can neither be left out nor swapped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Hybrid {
    v: u32,
    p: Vec<Tagged>,
}

impl Hybrid {
    fn new(ed: &[u8], ml: &[u8]) -> Self {
        let tag = |alg: &str, b: &[u8]| Tagged {
            alg: alg.into(),
            b: B64.encode(b),
        };
        Self {
            v: V,
            p: vec![tag(ALG_ED25519, ed), tag(ALG_ML_DSA_65, ml)],
        }
    }

    fn parts(&self) -> Result<(Vec<u8>, Vec<u8>), MeshError> {
        let [ed, ml] = self.p.as_slice() else {
            return Err(MeshError::Crypto("two keys or signatures expected".into()));
        };
        if self.v != V || ed.alg != ALG_ED25519 || ml.alg != ALG_ML_DSA_65 {
            return Err(MeshError::Crypto(
                "made with algorithms this version of NDM does not know".into(),
            ));
        }
        let dec = |t: &Tagged| {
            B64.decode(&t.b)
                .map_err(|_| MeshError::Crypto("bad base64 in a key or signature".into()))
        };
        Ok((dec(ed)?, dec(ml)?))
    }
}

/// The public keys of a device.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceKeys {
    ed: [u8; 32],
    keys: PublicKeys,
    wire: Hybrid,
    id: DeviceId,
}

impl fmt::Debug for DeviceKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceKeys({})", self.id)
    }
}

impl DeviceKeys {
    fn from_wire(wire: Hybrid) -> Result<Self, MeshError> {
        let (ed, ml) = wire.parts()?;
        let keys = PublicKeys::from_bytes(&ed, &ml).map_err(crypto)?;
        let mut h = blake3::Hasher::new_derive_key("NDM mesh v1 device id");
        h.update(&ed);
        h.update(&ml);
        let mut id = [0u8; 16];
        id.copy_from_slice(&h.finalize().as_bytes()[..16]);
        Ok(Self {
            ed: ed
                .try_into()
                .map_err(|_| MeshError::Crypto("bad ed25519 key".into()))?,
            keys,
            wire,
            id: DeviceId(id),
        })
    }

    /// The device they belong to.
    pub fn id(&self) -> DeviceId {
        self.id
    }

    /// Its iroh address: the Ed25519 key.
    pub(crate) fn node(&self) -> Result<EndpointId, MeshError> {
        EndpointId::from_bytes(&self.ed).map_err(|_| MeshError::Crypto("bad node key".into()))
    }

    /// Both signatures over `context` and `msg` must be good.
    pub(crate) fn verify(&self, context: &str, msg: &[u8], sig: &Hybrid) -> Result<(), MeshError> {
        let (ed, ml) = sig.parts()?;
        let input = signing_input(context, msg);
        // Both are always looked at.
        let ok = self.keys.verify_ed25519(&input, &ed) & self.keys.verify_ml_dsa_65(&input, &ml);
        ok.then_some(())
            .ok_or_else(|| MeshError::Crypto("a signature is not valid".into()))
    }

    /// The Ed25519 half alone, for short-lived high-volume signatures ([`crate::Mesh::sign`]).
    pub(crate) fn verify_ed25519(&self, context: &str, msg: &[u8], sig: &[u8]) -> bool {
        self.keys.verify_ed25519(&signing_input(context, msg), sig)
    }
}

impl Serialize for DeviceKeys {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.wire.serialize(s)
    }
}

impl<'de> Deserialize<'de> for DeviceKeys {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::from_wire(Hybrid::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

/// `context 0x00 msg`: what is signed, so that a signature for one purpose is worthless
/// for another. Contexts are constants without a zero byte.
fn signing_input(context: &str, msg: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(context.len() + 1 + msg.len());
    v.extend_from_slice(context.as_bytes());
    v.push(0);
    v.extend_from_slice(msg);
    v
}

fn crypto(e: impl fmt::Display) -> MeshError {
    MeshError::Crypto(e.to_string())
}

/// A device's private keys.
pub struct Identity {
    keys: SigningKeys,
    public: DeviceKeys,
}

/// The key file.
#[derive(Serialize, Deserialize)]
struct KeyFile {
    v: u32,
    alg: [String; 2],
    /// The two seeds in hex, in the order of `alg`.
    seeds: [String; 2],
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        self.seeds.iter_mut().for_each(Zeroize::zeroize);
    }
}

/// Protects the key file with something the file system does not have, such as a key in the
/// Android Keystore.
pub trait KeySeal: Send + Sync {
    /// What to write instead of `plain`.
    fn seal(&self, plain: &[u8]) -> std::io::Result<Vec<u8>>;
    /// What [`Self::seal`] was given. Must fail for anything else, a changed file too.
    fn open(&self, sealed: &[u8]) -> std::io::Result<Vec<u8>>;
}

impl fmt::Debug for dyn KeySeal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("KeySeal")
    }
}

impl Identity {
    /// Two fresh keys.
    pub fn generate() -> Result<Self, MeshError> {
        Self::from_keys(SigningKeys::generate().map_err(crypto)?)
    }

    fn from_keys(keys: SigningKeys) -> Result<Self, MeshError> {
        let p = keys.public().map_err(crypto)?;
        let dec = |s: String| B64.decode(s).map_err(crypto);
        let wire = Hybrid::new(&dec(p.ed25519_b64())?, &dec(p.ml_dsa_65_b64())?);
        Ok(Self {
            keys,
            public: DeviceKeys::from_wire(wire)?,
        })
    }

    /// Read the key file. `None` if there is none; one that cannot be read or opened is an
    /// error, never a reason to make new keys. One that others can read is made private again.
    pub fn load(file: &Path, seal: Option<&dyn KeySeal>) -> Result<Option<Self>, MeshError> {
        let mut text = match std::fs::read(file) {
            Ok(t) => Zeroizing::new(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if std::fs::metadata(file)?.permissions().mode() & 0o077 != 0 {
                tracing::warn!(file = %file.display(), "the device's keys were readable by others");
                std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))?;
            }
        }
        if let Some(s) = seal {
            text = Zeroizing::new(s.open(&text).map_err(|e| {
                MeshError::Crypto(format!("{} cannot be opened: {e}", file.display()))
            })?);
        }
        let bad = || MeshError::Crypto(format!("{} is not a key file", file.display()));
        let f: KeyFile = serde_json::from_slice(&text).map_err(|_| bad())?;
        if f.v != V || f.alg != [ALG_ED25519, ALG_ML_DSA_65] {
            return Err(bad());
        }
        let mut seeds = Zeroizing::new([[0u8; 32]; 2]);
        for (hex, seed) in f.seeds.iter().zip(seeds.iter_mut()) {
            hex::decode_to_slice(hex, seed).map_err(|_| bad())?;
        }
        let keys = SigningKeys::from_seeds(seeds[0], seeds[1]).map_err(crypto)?;
        Self::from_keys(keys).map(Some)
    }

    /// Write the key file, readable by its owner only from the start.
    pub fn save(&self, file: &Path, seal: Option<&dyn KeySeal>) -> Result<(), MeshError> {
        let (mut ed, mut ml) = self.keys.seeds();
        let f = KeyFile {
            v: V,
            alg: [ALG_ED25519.into(), ALG_ML_DSA_65.into()],
            seeds: [hex::encode(ed), hex::encode(ml)],
        };
        ed.zeroize();
        ml.zeroize();
        let text = Zeroizing::new(serde_json::to_vec(&f)?);
        match seal {
            None => ndm_proto::write_private_file(file, &text)?,
            Some(s) => ndm_proto::write_private_file(file, &s.seal(&text)?)?,
        }
        Ok(())
    }

    /// The public half.
    pub fn public(&self) -> &DeviceKeys {
        &self.public
    }

    /// The device's id.
    pub fn id(&self) -> DeviceId {
        self.public.id
    }

    pub(crate) fn node_key(&self) -> iroh::SecretKey {
        let (mut ed, mut ml) = self.keys.seeds();
        let key = iroh::SecretKey::from_bytes(&ed);
        ed.zeroize();
        ml.zeroize();
        key
    }

    /// Sign with both keys.
    pub(crate) fn sign(&self, context: &str, msg: &[u8]) -> Result<Hybrid, MeshError> {
        let [ed, ml] = self
            .keys
            .sign(&signing_input(context, msg))
            .map_err(crypto)?;
        Ok(Hybrid::new(&ed.bytes, &ml.bytes))
    }

    pub(crate) fn sign_ed25519(&self, context: &str, msg: &[u8]) -> [u8; 64] {
        let (mut ed, mut ml) = self.keys.seeds();
        let key = ed25519_dalek::SigningKey::from_bytes(&ed);
        ed.zeroize();
        ml.zeroize();
        key.sign(&signing_input(context, msg)).to_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_survive_a_restart_and_stay_private() {
        let dir = tempfile::tempdir().expect("tmp");
        let file = dir.path().join("cfg/mesh-identity.json");
        assert!(Identity::load(&file, None).expect("load").is_none());
        let a = Identity::generate().expect("keys");
        a.save(&file, None).expect("save");
        let b = Identity::load(&file, None).expect("load").expect("there");
        assert_eq!(a.public(), b.public());
        assert_eq!(a.node_key().public(), b.public().node().expect("node"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |p: &Path| std::fs::metadata(p).expect("m").permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600);
            assert_eq!(mode(file.parent().expect("dir")), 0o700);
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
            Identity::load(&file, None).expect("load");
            assert_eq!(mode(&file), 0o600, "tightened");
        }
        std::fs::write(&file, "{}").expect("write");
        assert!(
            Identity::load(&file, None).is_err(),
            "never replaced silently"
        );
    }

    /// Turns every bit around, and can be out of order.
    struct Toy {
        works: bool,
    }

    impl KeySeal for Toy {
        fn seal(&self, plain: &[u8]) -> std::io::Result<Vec<u8>> {
            Ok(b"toy"
                .iter()
                .copied()
                .chain(plain.iter().map(|b| !b))
                .collect())
        }
        fn open(&self, sealed: &[u8]) -> std::io::Result<Vec<u8>> {
            match sealed.strip_prefix(b"toy") {
                Some(b) if self.works => Ok(b.iter().map(|b| !b).collect()),
                _ => Err(std::io::Error::other("the keystore says no")),
            }
        }
    }

    #[test]
    fn a_sealed_key_file_gives_nothing_away_and_is_never_replaced() {
        let dir = tempfile::tempdir().expect("tmp");
        let file = dir.path().join("mesh-identity.json");
        let toy = Toy { works: true };
        assert!(Identity::load(&file, Some(&toy)).expect("load").is_none());
        let a = Identity::generate().expect("keys");
        a.save(&file, Some(&toy)).expect("save");
        let b = Identity::load(&file, Some(&toy)).expect("load");
        assert_eq!(a.public(), b.expect("there").public());

        let on_disk = std::fs::read(&file).expect("read");
        let (ed, ml) = a.keys.seeds();
        for seed in [ed, ml] {
            let hex = hex::encode(seed);
            for plain in [&seed[..], &seed[..8], hex.as_bytes(), &hex.as_bytes()[..16]] {
                assert!(!on_disk.windows(plain.len()).any(|w| w == plain));
            }
        }

        // The seal does not open it, or there is none any more, or the file never had one.
        let e = Identity::load(&file, Some(&Toy { works: false })).err();
        let e = e.expect("an error").to_string();
        assert!(
            e.contains("mesh-identity.json") && e.contains("the keystore says no"),
            "{e}"
        );
        assert!(Identity::load(&file, None).is_err());
        assert_eq!(std::fs::read(&file).expect("read"), on_disk, "still there");
        a.save(&file, None).expect("save");
        assert!(Identity::load(&file, Some(&toy)).is_err());
    }

    #[test]
    fn both_signatures_are_needed() {
        let (a, b) = (
            Identity::generate().expect("a"),
            Identity::generate().expect("b"),
        );
        let sig = a.sign("CTX", b"hi").expect("sign");
        assert!(a.public().verify("CTX", b"hi", &sig).is_ok());
        assert!(a.public().verify("CTX", b"ho", &sig).is_err());
        assert!(a.public().verify("CTY", b"hi", &sig).is_err());
        assert!(b.public().verify("CTX", b"hi", &sig).is_err());
        let other = b.sign("CTX", b"hi").expect("sign");
        for i in 0..2 {
            // One half forged, one half left out, the two swapped, another algorithm.
            let mut s = sig.clone();
            s.p[i] = other.p[i].clone();
            assert!(a.public().verify("CTX", b"hi", &s).is_err(), "half {i}");
            let mut s = sig.clone();
            s.p.remove(i);
            assert!(a.public().verify("CTX", b"hi", &s).is_err());
            let mut s = sig.clone();
            s.p[i].alg = "none".into();
            assert!(a.public().verify("CTX", b"hi", &s).is_err());
        }
        let mut s = sig.clone();
        s.p.swap(0, 1);
        assert!(a.public().verify("CTX", b"hi", &s).is_err());
        let mut s = sig;
        s.v = 2;
        assert!(a.public().verify("CTX", b"hi", &s).is_err());
    }

    #[test]
    fn ids_round_trip() {
        let id = Identity::generate().expect("keys").id();
        assert_eq!(id.to_string().parse::<DeviceId>().expect("id"), id);
        for bad in ["", "d1-", "d1-00", "d2-00000000000000000000000000000000"] {
            assert!(bad.parse::<DeviceId>().is_err());
        }
    }
}
