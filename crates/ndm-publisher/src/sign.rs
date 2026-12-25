//! Building signed documents: used by the `ndm-pubtool` binary (which sites run to
//! publish a manifest), and by tests. Never used by the client at run time.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde_json::{Value, json};

use crate::canon::canonicalize;
use crate::error::PublisherError;
use crate::keys::{PublicKeys, SigningKeys, Tag, signing_input};
use crate::types::KeyEntry;

/// Both signatures of `keys` over the canonical form of `body`, as JSON entries.
pub fn sign_body(tag: Tag, body: &Value, keys: &SigningKeys) -> Result<Vec<Value>, PublisherError> {
    let canon = canonicalize(body).map_err(PublisherError::Malformed)?;
    let key_id = keys.public()?.key_id();
    Ok(keys
        .sign(&signing_input(tag, &canon))?
        .into_iter()
        .map(|s| json!({"alg": s.alg, "key_id": key_id, "sig": B64.encode(&s.bytes)}))
        .collect())
}

/// A complete manifest file value, carrying the public half of `keys`. `rotation`
/// comes from [`sign_rotation`].
pub fn sign_manifest(
    body: &Value,
    keys: &SigningKeys,
    rotation: Option<&Value>,
) -> Result<Value, PublisherError> {
    Ok(json!({
        "body": body,
        "signatures": sign_body(Tag::Manifest, body, keys)?,
        "key": key_entry(&keys.public()?, None),
        "rotation": rotation,
    }))
}

/// The `rotation` object of a manifest: `statement` signed by the old key.
pub fn sign_rotation(statement: &Value, old: &SigningKeys) -> Result<Value, PublisherError> {
    Ok(json!({
        "statement": statement,
        "signatures": sign_body(Tag::KeyRotation, statement, old)?,
    }))
}

/// The `KeyEntry` of `keys`, as written in a manifest or rotation statement.
pub fn key_entry(keys: &PublicKeys, not_after: Option<i64>) -> KeyEntry {
    KeyEntry {
        key_id: keys.key_id(),
        ed25519: keys.ed25519_b64(),
        ml_dsa_65: keys.ml_dsa_65_b64(),
        not_after,
    }
}
