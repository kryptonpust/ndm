//! Verification of site manifests. Pure functions: the clock and the key NDM has
//! pinned for the domain come in as arguments.
//!
//! A manifest carries its own public key. It is accepted when both signatures verify
//! under that key and the key is one NDM trusts for the domain: the first key seen
//! (trust on first use), a key NDM has pinned before, or a new key introduced by a
//! rotation statement signed by a pinned one. A manifest signed by any other key is
//! reported as [`Trust::Changed`]; the caller decides what to do (nothing, unless the
//! person says to trust it).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use crate::canon::{canonicalize, parse_strict};
use crate::error::PublisherError;
use crate::keys::{ALG_ED25519, ALG_ML_DSA_65, PublicKeys, Tag, signing_input};
use crate::types::{
    Envelope, FileEntry, KeyEntry, ManifestBody, Pin, RotationEnvelope, RotationStatement,
    SCHEMA_MANIFEST, SCHEMA_ROTATION, SigEntry,
};

/// Largest manifest accepted.
pub const MAX_MANIFEST_BYTES: usize = 1 << 20;
/// Most files in one manifest.
pub const MAX_FILES: usize = 100_000;
/// Longest `expires_at - issued_at`.
pub const MAX_VALIDITY_SECS: i64 = 400 * 86_400;
/// Clock error tolerated for `issued_at`.
pub const CLOCK_SKEW_SECS: i64 = 300;
const MAX_SIGNATURES: usize = 8;

/// A decoded public key.
#[derive(Debug, Clone)]
pub struct TrustedKey {
    /// Derived id (checked against the bytes).
    pub key_id: String,
    /// The public keys.
    pub keys: PublicKeys,
    /// Retirement time, if any.
    pub not_after: Option<i64>,
}

/// How the manifest's key relates to what NDM has pinned for the domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// Nothing was pinned: this is the first key seen for the domain.
    FirstUse,
    /// Signed by a pinned key.
    Pinned,
    /// Signed by a new key that a pinned key vouched for.
    Rotated {
        /// The pinned key that signed the handover.
        old_key_id: String,
    },
    /// Signed by a key that is not pinned and has no valid handover. Its signatures
    /// do verify under the key the manifest carries.
    Changed,
}

/// A manifest whose signatures, domain and dates checked out. The serial and the
/// trust decision are for the caller to act on.
#[derive(Debug, Clone)]
pub struct VerifiedManifest {
    /// The site (as given to [`verify_manifest`]).
    pub domain: String,
    /// The key that signed it.
    pub key: KeyEntry,
    /// How that key relates to the pin.
    pub trust: Trust,
    /// Manifest serial.
    pub serial: u64,
    /// Issue time.
    pub issued_at: i64,
    /// Expiry.
    pub expires_at: i64,
    /// The validated files.
    pub files: Vec<FileEntry>,
}

fn parse_envelope(bytes: &[u8], limit: usize) -> Result<Envelope, PublisherError> {
    if bytes.len() > limit {
        return Err(PublisherError::TooLarge);
    }
    let v = parse_strict(bytes).map_err(PublisherError::Malformed)?;
    serde_json::from_value(v).map_err(|e| PublisherError::Malformed(e.to_string()))
}

/// True when `bytes` look like a manifest file at all: a JSON object with a `body`
/// and `signatures`. A site that answers `200` with an HTML page for unknown paths
/// does not have a manifest, and NDM says nothing about it.
pub fn looks_like_manifest(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|v| {
            v.as_object()
                .map(|o| o.contains_key("body") && o.contains_key("signatures"))
        })
        .unwrap_or(false)
}

/// Canonicalise `body`, then read the typed struct back from those very bytes, so
/// what was signed is exactly what is interpreted.
fn canonical_and_typed<T: DeserializeOwned>(body: &Value) -> Result<(Vec<u8>, T), PublisherError> {
    let canon = canonicalize(body).map_err(PublisherError::Malformed)?;
    let typed =
        serde_json::from_slice(&canon).map_err(|e| PublisherError::Malformed(e.to_string()))?;
    Ok((canon, typed))
}

/// Decode a [`KeyEntry`] and check its id against its bytes.
pub fn decode_key(e: &KeyEntry) -> Result<TrustedKey, PublisherError> {
    let keys = PublicKeys::from_b64(&e.ed25519, &e.ml_dsa_65)?;
    if keys.key_id() != e.key_id {
        return Err(PublisherError::KeyIdMismatch);
    }
    Ok(TrustedKey {
        key_id: e.key_id.clone(),
        keys,
        not_after: e.not_after,
    })
}

/// Both signatures of `key` over `tag || canon` must be present and valid.
pub fn check_hybrid(
    key: &PublicKeys,
    tag: Tag,
    canon: &[u8],
    sigs: &[SigEntry],
) -> Result<(), PublisherError> {
    if sigs.len() > MAX_SIGNATURES {
        return Err(PublisherError::Malformed("too many signatures".into()));
    }
    let id = key.key_id();
    let msg = signing_input(tag, canon);
    for (alg, verify) in [
        (
            ALG_ED25519,
            PublicKeys::verify_ed25519 as fn(&PublicKeys, &[u8], &[u8]) -> bool,
        ),
        (ALG_ML_DSA_65, PublicKeys::verify_ml_dsa_65),
    ] {
        let mut seen = false;
        let mut ok = false;
        for s in sigs.iter().filter(|s| s.alg == alg && s.key_id == id) {
            seen = true;
            if let Ok(raw) = B64.decode(&s.sig)
                && verify(key, &msg, &raw)
            {
                ok = true;
                break;
            }
        }
        if !seen {
            return Err(PublisherError::MissingSignature(alg));
        }
        if !ok {
            return Err(PublisherError::BadSignature(alg));
        }
    }
    Ok(())
}

/// The one key id the signatures of a document name.
pub fn signer_id(sigs: &[SigEntry]) -> Result<&str, PublisherError> {
    let mut id: Option<&str> = None;
    for s in sigs
        .iter()
        .filter(|s| s.alg == ALG_ED25519 || s.alg == ALG_ML_DSA_65)
    {
        match id {
            None => id = Some(&s.key_id),
            Some(i) if i == s.key_id => {}
            Some(_) => {
                return Err(PublisherError::Malformed(
                    "the signatures name different keys".into(),
                ));
            }
        }
    }
    id.ok_or(PublisherError::MissingSignature(ALG_ED25519))
}

/// `issued_at`/`expires_at` sanity against `now`.
pub fn check_dates(issued: i64, expires: i64, now: i64) -> Result<(), PublisherError> {
    if expires <= issued || expires - issued > MAX_VALIDITY_SECS || issued > now + CLOCK_SKEW_SECS {
        return Err(PublisherError::NotYetValid);
    }
    if now >= expires {
        return Err(PublisherError::Expired);
    }
    Ok(())
}

/// A rotation statement signed by a pinned key that introduces `signer`. Returns the
/// id of the pinned key, or why the handover does not hold.
fn check_rotation(
    pin: &Pin,
    domain: &str,
    signer: &str,
    rot: &RotationEnvelope,
    now: i64,
) -> Result<String, PublisherError> {
    let bad = |m: &str| PublisherError::BadRotation(m.to_string());
    let (canon, st): (_, RotationStatement) = canonical_and_typed(&rot.statement)?;
    if st.schema != SCHEMA_ROTATION {
        return Err(bad("unsupported schema"));
    }
    if st.domain != domain {
        return Err(bad("it is for another domain"));
    }
    let old = pin
        .keys
        .iter()
        .find(|k| k.key_id == st.old_key_id)
        .ok_or_else(|| bad("the old key is not the one NDM has pinned"))?;
    let old = decode_key(old)?;
    if old.not_after.is_some_and(|t| st.issued_at > t) {
        return Err(bad("the old key was retired"));
    }
    if signer_id(&rot.signatures)? != old.key_id {
        return Err(bad("not signed by the old key"));
    }
    check_hybrid(&old.keys, Tag::KeyRotation, &canon, &rot.signatures)?;
    check_dates(st.issued_at, st.expires_at, now)
        .map_err(|e| PublisherError::BadRotation(e.to_string()))?;
    let new = decode_key(&st.new_key)?;
    if new.key_id != signer {
        return Err(bad(
            "the manifest is signed by another key than the new one",
        ));
    }
    Ok(old.key_id)
}

/// Verify a manifest fetched from `domain`. `pin` is what NDM remembers for that
/// domain (`None` the first time). The serial is not checked here (see
/// [`check_serial`]); a manifest with [`Trust::Changed`] is returned, not refused, so
/// the caller can report it.
pub fn verify_manifest(
    bytes: &[u8],
    domain: &str,
    pin: Option<&Pin>,
    now: i64,
) -> Result<VerifiedManifest, PublisherError> {
    let env = parse_envelope(bytes, MAX_MANIFEST_BYTES)?;
    let (canon, body): (_, ManifestBody) = canonical_and_typed(&env.body)?;
    let signer = signer_id(&env.signatures)?.to_string();
    let entry = env
        .key
        .clone()
        .ok_or_else(|| PublisherError::Malformed("the manifest carries no public key".into()))?;
    let key = decode_key(&entry)?;
    if key.key_id != signer {
        return Err(PublisherError::Malformed(
            "the signatures were not made with the key the manifest carries".into(),
        ));
    }
    check_hybrid(&key.keys, Tag::Manifest, &canon, &env.signatures)?;
    if body.schema != SCHEMA_MANIFEST {
        return Err(PublisherError::Malformed(format!(
            "unsupported schema {:?}",
            body.schema
        )));
    }
    if body.publisher.domain != domain {
        return Err(PublisherError::WrongDomain(body.publisher.domain));
    }
    check_dates(body.issued_at, body.expires_at, now)?;
    if body.files.len() > MAX_FILES {
        return Err(PublisherError::Malformed("too many files".into()));
    }
    let trust = match pin {
        None => Trust::FirstUse,
        Some(p) if p.keys.iter().any(|k| k.key_id == signer) => Trust::Pinned,
        Some(p) => match env
            .rotation
            .as_ref()
            .map(|r| check_rotation(p, domain, &signer, r, now))
        {
            Some(Ok(old_key_id)) => Trust::Rotated { old_key_id },
            _ => Trust::Changed,
        },
    };
    let mut files = body.files;
    for f in &mut files {
        validate_file(f)?;
    }
    Ok(VerifiedManifest {
        domain: domain.to_string(),
        key: entry,
        trust,
        serial: body.serial,
        issued_at: body.issued_at,
        expires_at: body.expires_at,
        files,
    })
}

/// A serial lower than one already accepted is a rollback.
pub fn check_serial(serial: u64, seen: u64) -> Result<(), PublisherError> {
    if serial < seen {
        return Err(PublisherError::Rollback { got: serial, seen });
    }
    Ok(())
}

/// The pin after accepting `m`: first use pins the manifest's key; a rotation swaps
/// the old key for the new one; otherwise it stays as it is.
pub fn pin_after(pin: Option<&Pin>, m: &VerifiedManifest, now: i64) -> Pin {
    match (&m.trust, pin) {
        (Trust::FirstUse, _) | (_, None) => Pin {
            first_seen: now,
            keys: vec![m.key.clone()],
        },
        (Trust::Pinned | Trust::Changed, Some(p)) => p.clone(),
        (Trust::Rotated { old_key_id }, Some(p)) => {
            let mut keys: Vec<KeyEntry> = p
                .keys
                .iter()
                .filter(|k| &k.key_id != old_key_id)
                .cloned()
                .collect();
            keys.push(m.key.clone());
            Pin {
                first_seen: p.first_seen,
                keys,
            }
        }
    }
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_file(f: &FileEntry) -> Result<(), PublisherError> {
    let bad = |m: &str| PublisherError::Malformed(m.to_string());
    if f.path.is_none() && f.url.is_none() {
        return Err(bad("a file has neither path nor url"));
    }
    if let Some(p) = &f.path
        && (!p.starts_with('/') || p.contains(['?', '#']))
    {
        return Err(bad("a file path must be an absolute URL path"));
    }
    for u in f.url.iter().chain(f.mirrors.iter()) {
        let url = Url::parse(u).map_err(|_| bad("a file url is not a URL"))?;
        if url.scheme() != "https" {
            return Err(bad("file urls must be https"));
        }
    }
    if !is_hex64(&f.sha256) || !is_hex64(&f.blake3) {
        return Err(bad("digests must be 64 lower-case hex digits"));
    }
    Ok(())
}
