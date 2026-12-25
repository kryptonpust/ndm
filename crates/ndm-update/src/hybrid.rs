//! The hybrid signature of the feed, built only from the `ndm-publisher` primitives:
//! canonical JSON (`canon`), key generation / signing (`SigningKeys`) and the two
//! verify functions of `PublicKeys`. Same envelope as the publisher documents
//! (`{"body", "signatures": [{alg, key_id, sig}]}`) but its own domain-separation tag.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ndm_publisher::canon::{canonicalize, parse_strict};
use ndm_publisher::{ALG_ED25519, ALG_ML_DSA_65, PublicKeys, SigningKeys};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::UpdateError;

/// Domain separation: what is signed is `TAG 0x00 canonical_body`, so a signature made
/// for a publisher manifest or key list can never verify as a feed.
const TAG: &[u8] = b"NDM-UPDATE-FEED-V1";
const MAX_SIGNATURES: usize = 8;

fn input(canon: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(canon.len() + TAG.len() + 1);
    v.extend_from_slice(TAG);
    v.push(0);
    v.extend_from_slice(canon);
    v
}

fn bad(m: impl Into<String>) -> UpdateError {
    UpdateError::Malformed(m.into())
}

/// The `signatures` array for `body`.
pub(crate) fn sign(body: &Value, key: &SigningKeys) -> Result<Vec<Value>, UpdateError> {
    let canon = canonicalize(body).map_err(bad)?;
    let id = key.public().map_err(|e| bad(e.to_string()))?.key_id();
    Ok(key
        .sign(&input(&canon))
        .map_err(|e| bad(e.to_string()))?
        .into_iter()
        .map(|s| json!({"alg": s.alg, "key_id": id, "sig": B64.encode(&s.bytes)}))
        .collect())
}

/// Verify `bytes` (an envelope) against `keys`: one trusted key must have signed with
/// **both** algorithms. Returns the body read from the canonical bytes that were signed.
pub(crate) fn verify<T: DeserializeOwned>(
    bytes: &[u8],
    limit: usize,
    keys: &[PublicKeys],
) -> Result<T, UpdateError> {
    if bytes.len() > limit {
        return Err(bad("the feed is too large"));
    }
    let env = parse_strict(bytes).map_err(bad)?;
    let body = env.get("body").ok_or_else(|| bad("no body"))?;
    let sigs = env
        .get("signatures")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("no signatures"))?;
    if sigs.len() > MAX_SIGNATURES {
        return Err(bad("too many signatures"));
    }
    let canon = canonicalize(body).map_err(bad)?;
    let msg = input(&canon);
    let field = |s: &Value, k: &str| s.get(k).and_then(Value::as_str).map(str::to_owned);
    let signer = sigs
        .iter()
        .filter_map(|s| field(s, "key_id"))
        .next()
        .ok_or_else(|| UpdateError::Signature("it carries no signature".into()))?;
    let key = keys
        .iter()
        .find(|k| k.key_id() == signer)
        .ok_or_else(|| UpdateError::Signature(format!("signed by an unknown key ({signer})")))?;
    for (alg, verify) in [
        (
            ALG_ED25519,
            PublicKeys::verify_ed25519 as fn(&PublicKeys, &[u8], &[u8]) -> bool,
        ),
        (ALG_ML_DSA_65, PublicKeys::verify_ml_dsa_65),
    ] {
        let mine: Vec<&Value> = sigs
            .iter()
            .filter(|s| {
                field(s, "alg").as_deref() == Some(alg)
                    && field(s, "key_id") == Some(signer.clone())
            })
            .collect();
        if mine.is_empty() {
            return Err(UpdateError::Signature(format!("no {alg} signature")));
        }
        let ok = mine.iter().any(|s| {
            field(s, "sig")
                .and_then(|x| B64.decode(x).ok())
                .is_some_and(|raw| verify(key, &msg, &raw))
        });
        if !ok {
            return Err(UpdateError::Signature(format!(
                "the {alg} signature does not verify"
            )));
        }
    }
    serde_json::from_slice(&canon).map_err(|e| bad(e.to_string()))
}
