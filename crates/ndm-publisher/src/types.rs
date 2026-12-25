//! The documents of format v1 (see `docs/publisher-manifest.md`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Schema string of a manifest body.
pub const SCHEMA_MANIFEST: &str = "ndm-manifest/1";
/// Schema string of a key-rotation statement.
pub const SCHEMA_ROTATION: &str = "ndm-key-rotation/1";

/// One signature entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigEntry {
    /// `ed25519` or `ml-dsa-65`.
    pub alg: String,
    /// Id of the signing key.
    pub key_id: String,
    /// The signature, base64url without padding.
    pub sig: String,
}

/// A manifest file: the signed `body`, its signatures and the public key that made them.
#[derive(Debug, Clone, Deserialize)]
pub struct Envelope {
    /// The signed object.
    pub body: Value,
    /// Signatures over the canonical body.
    #[serde(default)]
    pub signatures: Vec<SigEntry>,
    /// The public key the signatures were made with. Not signed itself: its id is
    /// derived from its bytes and both signatures must verify under it.
    #[serde(default)]
    pub key: Option<KeyEntry>,
    /// A key-rotation statement, when the signing key is new.
    #[serde(default)]
    pub rotation: Option<RotationEnvelope>,
}

/// A rotation statement with the old key's signatures.
#[derive(Debug, Clone, Deserialize)]
pub struct RotationEnvelope {
    /// The signed statement ([`RotationStatement`]).
    pub statement: Value,
    /// Signatures by the old key.
    #[serde(default)]
    pub signatures: Vec<SigEntry>,
}

/// A public key as written in a manifest or rotation statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEntry {
    /// Derived key id.
    pub key_id: String,
    /// Ed25519 public key, base64url.
    pub ed25519: String,
    /// ML-DSA-65 public key, base64url.
    pub ml_dsa_65: String,
    /// Keys retired at this time sign nothing issued later (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after: Option<i64>,
}

/// Body of a manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestBody {
    /// Must be [`SCHEMA_MANIFEST`].
    pub schema: String,
    /// Who publishes.
    pub publisher: ManifestPublisher,
    /// Increases with every manifest.
    pub serial: u64,
    /// Unix seconds.
    pub issued_at: i64,
    /// Unix seconds.
    pub expires_at: i64,
    /// The files.
    pub files: Vec<FileEntry>,
}

/// The `publisher` object of a manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestPublisher {
    /// Informational; NDM does not use it.
    #[serde(default)]
    pub id: String,
    /// Informational; NDM does not use it.
    #[serde(default)]
    pub name: String,
    /// Must equal the site the manifest was fetched from (`host`, or `host:port`
    /// for a non-default port).
    pub domain: String,
}

/// One file of a manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Absolute URL path on the site the manifest came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Absolute `https` URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256, lower-case hex.
    pub sha256: String,
    /// BLAKE3, lower-case hex.
    pub blake3: String,
    /// More absolute `https` URLs serving the same bytes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
}

/// Body of a key-rotation statement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RotationStatement {
    /// Must be [`SCHEMA_ROTATION`].
    pub schema: String,
    /// The publisher's domain.
    pub domain: String,
    /// The key NDM has pinned for the domain, which vouches for the new one.
    pub old_key_id: String,
    /// The new key.
    pub new_key: KeyEntry,
    /// Unix seconds.
    pub issued_at: i64,
    /// Unix seconds.
    pub expires_at: i64,
}

/// The keys NDM remembers for a domain (trust on first use). Stored as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    /// When the domain's keys were first seen, Unix seconds.
    pub first_seen: i64,
    /// The pinned keys, in full (a rotation statement is checked against them).
    pub keys: Vec<KeyEntry>,
}
