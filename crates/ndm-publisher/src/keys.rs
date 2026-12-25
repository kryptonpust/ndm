//! Hybrid keys: Ed25519 (`ed25519-dalek`) + ML-DSA-65 (`aws-lc-rs`). Both must verify.
//! No primitives are implemented here; this only wires the two libraries together.

use aws_lc_rs::rand::fill;
use aws_lc_rs::signature::{
    KeyPair as _, ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair, UnparsedPublicKey,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroize;

use crate::error::PublisherError;

/// Ed25519 public key length.
pub const ED25519_PK_LEN: usize = 32;
/// Ed25519 signature length.
pub const ED25519_SIG_LEN: usize = 64;
/// ML-DSA-65 public key length (FIPS 204).
pub const ML_DSA_65_PK_LEN: usize = 1952;
/// ML-DSA-65 signature length (FIPS 204).
pub const ML_DSA_65_SIG_LEN: usize = 3309;
/// Wire name of the Ed25519 algorithm.
pub const ALG_ED25519: &str = "ed25519";
/// Wire name of the ML-DSA-65 algorithm.
pub const ALG_ML_DSA_65: &str = "ml-dsa-65";

/// What a signature is over; mixed into the signed bytes so a signature for one kind
/// of document cannot be replayed as another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tag {
    /// A publisher manifest.
    Manifest,
    /// Reserved: the key list of an earlier design. Nothing is signed with it now;
    /// the tag stays so the numbering and the documented tags do not move.
    KeyList,
    /// A key-rotation statement.
    KeyRotation,
}

impl Tag {
    fn bytes(self) -> &'static [u8] {
        match self {
            Tag::Manifest => b"NDM-MANIFEST-V1",
            Tag::KeyList => b"NDM-KEYLIST-V1",
            Tag::KeyRotation => b"NDM-KEYROTATION-V1",
        }
    }
}

/// `TAG 0x00 canonical_body`: the bytes both algorithms sign.
pub fn signing_input(tag: Tag, canonical_body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(canonical_body.len() + 24);
    v.extend_from_slice(tag.bytes());
    v.push(0);
    v.extend_from_slice(canonical_body);
    v
}

/// The public half of a hybrid key.
#[derive(Clone, PartialEq, Eq)]
pub struct PublicKeys {
    ed25519: [u8; ED25519_PK_LEN],
    ml_dsa_65: Vec<u8>,
}

impl std::fmt::Debug for PublicKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PublicKeys({})", self.key_id())
    }
}

impl PublicKeys {
    /// Build from raw key bytes, checking lengths and that the Ed25519 point decodes.
    pub fn from_bytes(ed25519: &[u8], ml_dsa_65: &[u8]) -> Result<Self, PublisherError> {
        let ed: [u8; ED25519_PK_LEN] = ed25519
            .try_into()
            .map_err(|_| PublisherError::Malformed("ed25519 public key must be 32 bytes".into()))?;
        VerifyingKey::from_bytes(&ed)
            .map_err(|_| PublisherError::Malformed("ed25519 public key is not valid".into()))?;
        if ml_dsa_65.len() != ML_DSA_65_PK_LEN {
            return Err(PublisherError::Malformed(format!(
                "ml-dsa-65 public key must be {ML_DSA_65_PK_LEN} bytes"
            )));
        }
        Ok(Self {
            ed25519: ed,
            ml_dsa_65: ml_dsa_65.to_vec(),
        })
    }

    /// Build from the base64url strings of a manifest or rotation statement.
    pub fn from_b64(ed25519: &str, ml_dsa_65: &str) -> Result<Self, PublisherError> {
        let dec = |s: &str| {
            B64.decode(s)
                .map_err(|_| PublisherError::Malformed("public key is not base64url".into()))
        };
        Self::from_bytes(&dec(ed25519)?, &dec(ml_dsa_65)?)
    }

    /// Ed25519 half, base64url.
    pub fn ed25519_b64(&self) -> String {
        B64.encode(self.ed25519)
    }

    /// ML-DSA-65 half, base64url.
    pub fn ml_dsa_65_b64(&self) -> String {
        B64.encode(&self.ml_dsa_65)
    }

    /// The derived key id: `k1-` + 32 hex digits of
    /// `SHA-256("NDM-KEYID-V1" 0x00 ed25519 ml_dsa_65)`.
    pub fn key_id(&self) -> String {
        let mut h = Sha256::new();
        h.update(b"NDM-KEYID-V1\0");
        h.update(self.ed25519);
        h.update(&self.ml_dsa_65);
        let d = h.finalize();
        format!("k1-{}", hex::encode(&d[..16]))
    }

    /// Verify one signature with the Ed25519 half. `sig` must be 64 bytes.
    pub fn verify_ed25519(&self, msg: &[u8], sig: &[u8]) -> bool {
        let Ok(sig) = <[u8; ED25519_SIG_LEN]>::try_from(sig) else {
            return false;
        };
        let Ok(vk) = VerifyingKey::from_bytes(&self.ed25519) else {
            return false;
        };
        vk.verify_strict(msg, &Signature::from_bytes(&sig)).is_ok()
    }

    /// Verify one signature with the ML-DSA-65 half. `sig` must be 3309 bytes.
    pub fn verify_ml_dsa_65(&self, msg: &[u8], sig: &[u8]) -> bool {
        sig.len() == ML_DSA_65_SIG_LEN
            && UnparsedPublicKey::new(&ML_DSA_65, &self.ml_dsa_65)
                .verify(msg, sig)
                .is_ok()
    }
}

/// One signature of a hybrid pair, as stored in a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSignature {
    /// Algorithm name on the wire.
    pub alg: &'static str,
    /// The signature bytes.
    pub bytes: Vec<u8>,
}

/// The private half of a hybrid key: two 32-byte seeds. Used by the signing tool and
/// by tests (which generate ephemeral keys); the client never holds one.
pub struct SigningKeys {
    ed25519_seed: [u8; 32],
    ml_dsa_seed: [u8; 32],
}

impl Drop for SigningKeys {
    fn drop(&mut self) {
        self.ed25519_seed.zeroize();
        self.ml_dsa_seed.zeroize();
    }
}

impl SigningKeys {
    /// A fresh random key pair (seeds from the OS RNG via aws-lc-rs).
    pub fn generate() -> Result<Self, PublisherError> {
        let mut ed = [0u8; 32];
        let mut ml = [0u8; 32];
        fill(&mut ed)
            .map_err(|_| PublisherError::Crypto("random number generator failed".into()))?;
        fill(&mut ml)
            .map_err(|_| PublisherError::Crypto("random number generator failed".into()))?;
        Self::from_seeds(ed, ml)
    }

    /// Rebuild from stored seeds.
    pub fn from_seeds(
        ed25519_seed: [u8; 32],
        ml_dsa_seed: [u8; 32],
    ) -> Result<Self, PublisherError> {
        let k = Self {
            ed25519_seed,
            ml_dsa_seed,
        };
        k.ml_dsa()?; // reject a bad seed now
        Ok(k)
    }

    /// The two seeds (for writing the key file).
    pub fn seeds(&self) -> ([u8; 32], [u8; 32]) {
        (self.ed25519_seed, self.ml_dsa_seed)
    }

    fn ml_dsa(&self) -> Result<PqdsaKeyPair, PublisherError> {
        PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &self.ml_dsa_seed)
            .map_err(|_| PublisherError::Crypto("invalid ml-dsa-65 seed".into()))
    }

    /// The public keys.
    pub fn public(&self) -> Result<PublicKeys, PublisherError> {
        let ed = SigningKey::from_bytes(&self.ed25519_seed).verifying_key();
        let ml = self.ml_dsa()?;
        PublicKeys::from_bytes(ed.as_bytes(), ml.public_key().as_ref())
    }

    /// Sign `msg` with both algorithms (Ed25519 first).
    pub fn sign(&self, msg: &[u8]) -> Result<[RawSignature; 2], PublisherError> {
        let ed = SigningKey::from_bytes(&self.ed25519_seed).sign(msg);
        let ml = self.ml_dsa()?;
        let mut sig = vec![0u8; ML_DSA_65_SIG_LEN];
        let n = ml
            .sign(msg, &mut sig)
            .map_err(|_| PublisherError::Crypto("ml-dsa-65 signing failed".into()))?;
        sig.truncate(n);
        Ok([
            RawSignature {
                alg: ALG_ED25519,
                bytes: ed.to_bytes().to_vec(),
            },
            RawSignature {
                alg: ALG_ML_DSA_65,
                bytes: sig,
            },
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_the_documented_encodings() {
        let k = SigningKeys::generate().expect("keygen");
        let p = k.public().expect("public");
        assert_eq!(p.ml_dsa_65.len(), ML_DSA_65_PK_LEN);
        let sigs = k.sign(b"hello").expect("sign");
        assert_eq!(sigs[0].bytes.len(), ED25519_SIG_LEN);
        assert_eq!(sigs[1].bytes.len(), ML_DSA_65_SIG_LEN);
        assert!(p.verify_ed25519(b"hello", &sigs[0].bytes));
        assert!(p.verify_ml_dsa_65(b"hello", &sigs[1].bytes));
        assert!(!p.verify_ed25519(b"hellp", &sigs[0].bytes));
        assert!(!p.verify_ml_dsa_65(b"hellp", &sigs[1].bytes));
    }

    #[test]
    fn seeds_are_deterministic_and_key_id_is_derived() {
        let a = SigningKeys::from_seeds([1; 32], [2; 32]).expect("a");
        let b = SigningKeys::from_seeds([1; 32], [2; 32]).expect("b");
        let c = SigningKeys::from_seeds([1; 32], [3; 32]).expect("c");
        let (pa, pb, pc) = (
            a.public().expect("pa"),
            b.public().expect("pb"),
            c.public().expect("pc"),
        );
        assert_eq!(pa, pb);
        assert_ne!(pa.key_id(), pc.key_id());
        assert!(pa.key_id().starts_with("k1-"));
        assert_eq!(pa.key_id().len(), 3 + 32);
    }

    #[test]
    fn wrong_lengths_are_rejected() {
        let p = SigningKeys::generate().expect("k").public().expect("p");
        assert!(PublicKeys::from_bytes(&[0; 31], &p.ml_dsa_65).is_err());
        assert!(PublicKeys::from_bytes(&p.ed25519, &p.ml_dsa_65[1..]).is_err());
        assert!(!p.verify_ed25519(b"x", &[0; 63]));
        assert!(!p.verify_ml_dsa_65(b"x", &[0; 100]));
    }
}
