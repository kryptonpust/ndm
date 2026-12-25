//! The signed update feed: format, signing (release tool, tests) and verification.
//!
//! One file per channel, `{"body": {...}, "signatures": [...]}`, canonical JSON (RFC 8785
//! subset, the same as the publisher manifests) signed with Ed25519 **and** ML-DSA-65 by
//! the *update key*, which is not the publisher root key and has its own signing tag
//! (`NDM-UPDATE-FEED-V1`). Both must verify. The body carries the SHA-256 and BLAKE3 of
//! every artifact, so trusting the feed means trusting the files.

use ndm_publisher::{PublicKeys, SigningKeys};
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::Url;

use crate::channel::Channel;
use crate::{UpdateError, hybrid};

/// Schema string of a feed body.
pub const SCHEMA_FEED: &str = "ndm-update/1";
/// Largest feed accepted.
pub const MAX_FEED_BYTES: usize = 256 * 1024;
/// Largest artifact accepted (the feed's `size` must not exceed it).
pub const MAX_ARTIFACT_BYTES: u64 = 2 << 30;
/// Most artifacts in one feed.
pub const MAX_ARTIFACTS: usize = 64;

/// One installable file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    /// `linux`, `windows` or `macos` (Rust's `std::env::consts::OS`).
    pub os: String,
    /// `x86_64` or `aarch64` (Rust's `std::env::consts::ARCH`).
    pub arch: String,
    /// `appimage`, `deb`, `nsis`, `msi` or `dmg`.
    pub format: String,
    /// Absolute `https` URL.
    pub url: String,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256, lower-case hex.
    pub sha256: String,
    /// BLAKE3, lower-case hex.
    pub blake3: String,
}

/// The signed body of a feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedBody {
    /// Must be [`SCHEMA_FEED`].
    pub schema: String,
    /// `stable` or `beta`; must be the channel that was asked for.
    pub channel: String,
    /// Semantic version of the release.
    pub version: String,
    /// Unix seconds; the feed is not valid before it.
    pub released_at: i64,
    /// Unix seconds; the feed is not valid after it (re-sign before).
    pub expires_at: i64,
    /// The lowest daemon API version the new app can drive.
    pub min_daemon_api: u32,
    /// The files.
    pub artifacts: Vec<Artifact>,
    /// Release notes page (`https`).
    pub notes_url: String,
}

/// A complete feed file for `body`, signed by `key` (the update key).
pub fn sign_feed(body: &FeedBody, key: &SigningKeys) -> Result<Vec<u8>, UpdateError> {
    let v = serde_json::to_value(body).map_err(|e| UpdateError::Malformed(e.to_string()))?;
    let sigs = hybrid::sign(&v, key)?;
    let file = json!({ "body": v, "signatures": sigs });
    let mut bytes =
        serde_json::to_vec_pretty(&file).map_err(|e| UpdateError::Malformed(e.to_string()))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// What a feed is checked against.
#[derive(Debug, Clone)]
pub struct FeedCheck<'a> {
    /// The channel that was requested.
    pub channel: Channel,
    /// Version of the running app.
    pub current: &'a Version,
    /// Highest feed version accepted before (rollback guard), if any.
    pub highest_seen: Option<&'a Version>,
    /// Now, Unix seconds.
    pub now: i64,
}

/// A feed that passed every check.
#[derive(Debug, Clone)]
pub struct VerifiedFeed {
    /// The body.
    pub body: FeedBody,
    /// Its parsed version.
    pub version: Version,
}

impl VerifiedFeed {
    /// Is the release newer than the running app?
    pub fn is_newer_than(&self, current: &Version) -> bool {
        self.version > *current
    }
}

/// Verify `bytes` against the update `keys`: both signatures, schema, channel, dates,
/// shape of every artifact, and that the version does not go back. A feed with a
/// version below the running app's is *valid* (the caller says "up to date"); one below
/// `highest_seen` is a rollback and is refused.
pub fn verify_feed(
    bytes: &[u8],
    keys: &[PublicKeys],
    chk: &FeedCheck<'_>,
) -> Result<VerifiedFeed, UpdateError> {
    let body: FeedBody = hybrid::verify(bytes, MAX_FEED_BYTES, keys)?;
    let bad = |m: String| UpdateError::Malformed(m);
    if body.schema != SCHEMA_FEED {
        return Err(bad(format!("unsupported schema {:?}", body.schema)));
    }
    if body.channel != chk.channel.as_str() {
        return Err(bad(format!(
            "it is for the {} channel, not {}",
            body.channel,
            chk.channel.as_str()
        )));
    }
    check_dates(body.released_at, body.expires_at, chk.now)?;
    let version = Version::parse(&body.version)
        .map_err(|e| bad(format!("version {:?}: {e}", body.version)))?;
    if let Some(seen) = chk.highest_seen
        && version < *seen
    {
        return Err(UpdateError::Downgrade {
            got: version.to_string(),
            seen: seen.to_string(),
        });
    }
    if body.artifacts.len() > MAX_ARTIFACTS {
        return Err(bad("too many files".into()));
    }
    check_url(&body.notes_url).map_err(|m| bad(format!("notes_url: {m}")))?;
    for a in &body.artifacts {
        check_artifact(a)?;
    }
    Ok(VerifiedFeed { body, version })
}

/// Longest validity of a feed.
const MAX_VALIDITY_SECS: i64 = 400 * 86_400;
/// Clock error tolerated for `released_at`.
const CLOCK_SKEW_SECS: i64 = 300;

fn check_dates(released: i64, expires: i64, now: i64) -> Result<(), UpdateError> {
    if expires <= released
        || expires - released > MAX_VALIDITY_SECS
        || released > now + CLOCK_SKEW_SECS
    {
        return Err(UpdateError::Expired(
            "its dates are not valid (is the clock right?)".into(),
        ));
    }
    if now >= expires {
        return Err(UpdateError::Expired("it expired".into()));
    }
    Ok(())
}

fn check_artifact(a: &Artifact) -> Result<(), UpdateError> {
    let bad = |m: &str| UpdateError::Malformed(format!("{} {} {}: {m}", a.os, a.arch, a.format));
    let word = |s: &str| {
        !s.is_empty()
            && s.len() <= 16
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    if !word(&a.os) || !word(&a.arch) || !word(&a.format) {
        return Err(bad("os, arch and format must be short lower-case words"));
    }
    check_url(&a.url).map_err(|m| bad(&format!("url: {m}")))?;
    if a.size == 0 || a.size > MAX_ARTIFACT_BYTES {
        return Err(bad("size is out of range"));
    }
    let hex64 =
        |s: &str| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !hex64(&a.sha256) || !hex64(&a.blake3) {
        return Err(bad("hashes must be 64 lower-case hex digits"));
    }
    Ok(())
}

/// Artifact and notes URLs are absolute `https` URLs without credentials. (Tests may
/// also use a loopback `http` URL; that exception does not exist outside `cfg(test)`.)
pub(crate) fn check_url(s: &str) -> Result<(), String> {
    if s.len() > 2048 {
        return Err("too long".into());
    }
    let u = Url::parse(s).map_err(|e| e.to_string())?;
    if !u.username().is_empty() || u.password().is_some() {
        return Err("it must not carry credentials".into());
    }
    let host_ok = u.host_str().is_some_and(|h| !h.is_empty());
    match u.scheme() {
        "https" if host_ok => Ok(()),
        #[cfg(test)]
        "http" if matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")) => Ok(()),
        _ => Err("it must be an https URL".into()),
    }
}

/// The artifact for this machine and install format, if the feed has one.
pub fn pick<'a>(body: &'a FeedBody, os: &str, arch: &str, format: &str) -> Option<&'a Artifact> {
    body.artifacts
        .iter()
        .find(|a| a.os == os && a.arch == arch && a.format == format)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::Engine as _;
    use serde_json::Value;

    pub(crate) const NOW: i64 = 1_800_000_000;

    pub(crate) fn body(version: &str) -> FeedBody {
        FeedBody {
            schema: SCHEMA_FEED.into(),
            channel: "stable".into(),
            version: version.into(),
            released_at: NOW - 100,
            expires_at: NOW + 30 * 86_400,
            min_daemon_api: 1,
            artifacts: vec![Artifact {
                os: "linux".into(),
                arch: "x86_64".into(),
                format: "appimage".into(),
                url: "https://updates.example/ndm/NDM.AppImage".into(),
                size: 1234,
                sha256: "a".repeat(64),
                blake3: "b".repeat(64),
            }],
            notes_url: "https://example.org/notes".into(),
        }
    }

    fn v(s: &str) -> Version {
        Version::parse(s).expect("version")
    }

    fn chk<'a>(current: &'a Version, seen: Option<&'a Version>) -> FeedCheck<'a> {
        FeedCheck {
            channel: Channel::Stable,
            current,
            highest_seen: seen,
            now: NOW,
        }
    }

    fn keys() -> (SigningKeys, Vec<PublicKeys>) {
        let k = SigningKeys::generate().expect("keygen");
        let p = k.public().expect("public");
        (k, vec![p])
    }

    #[test]
    fn a_good_feed_verifies() {
        let (k, pk) = keys();
        let bytes = sign_feed(&body("0.2.0"), &k).expect("sign");
        let cur = v("0.1.0");
        let ok = verify_feed(&bytes, &pk, &chk(&cur, None)).expect("verify");
        assert_eq!(ok.version, v("0.2.0"));
        assert!(ok.is_newer_than(&cur));
        assert!(pick(&ok.body, "linux", "x86_64", "appimage").is_some());
        assert!(pick(&ok.body, "linux", "aarch64", "appimage").is_none());
    }

    /// Rewrite the signature list of a signed feed.
    fn with_sigs(bytes: &[u8], keep: impl Fn(&Value) -> bool) -> Vec<u8> {
        let mut v: Value = serde_json::from_slice(bytes).expect("json");
        let sigs: Vec<Value> = v["signatures"]
            .as_array()
            .expect("sigs")
            .iter()
            .filter(|s| keep(s))
            .cloned()
            .collect();
        v["signatures"] = Value::Array(sigs);
        serde_json::to_vec(&v).expect("ser")
    }

    #[test]
    fn each_signature_alone_is_not_enough() {
        let (k, pk) = keys();
        let bytes = sign_feed(&body("0.2.0"), &k).expect("sign");
        let cur = v("0.1.0");
        for keep in ["ed25519", "ml-dsa-65"] {
            let one = with_sigs(&bytes, |s| s["alg"] == keep);
            let err = verify_feed(&one, &pk, &chk(&cur, None)).expect_err("one signature");
            assert!(
                matches!(&err, UpdateError::Signature(m) if m.starts_with("no ")),
                "{keep}: {err:?}"
            );
        }
        // Both present but one of them is garbage of the right length.
        for broken in ["ed25519", "ml-dsa-65"] {
            let mut j: Value = serde_json::from_slice(&bytes).expect("json");
            for s in j["signatures"].as_array_mut().expect("sigs") {
                if s["alg"] == broken {
                    let len = base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .decode(s["sig"].as_str().expect("sig"))
                        .expect("b64")
                        .len();
                    s["sig"] = Value::String(
                        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(vec![7u8; len]),
                    );
                }
            }
            let err = verify_feed(&serde_json::to_vec(&j).expect("ser"), &pk, &chk(&cur, None))
                .expect_err("bad signature");
            assert!(
                matches!(&err, UpdateError::Signature(m) if m.contains("does not verify")),
                "{broken}: {err:?}"
            );
        }
    }

    #[test]
    fn tampering_and_the_wrong_key_fail() {
        let (k, pk) = keys();
        let bytes = sign_feed(&body("0.2.0"), &k).expect("sign");
        let cur = v("0.1.0");
        // Change the artifact URL after signing.
        let mut j: Value = serde_json::from_slice(&bytes).expect("json");
        j["body"]["artifacts"][0]["url"] = "https://evil.example/NDM.AppImage".into();
        let err = verify_feed(&serde_json::to_vec(&j).expect("ser"), &pk, &chk(&cur, None))
            .expect_err("tampered");
        assert!(matches!(err, UpdateError::Signature(_)), "{err:?}");
        // Signed by another (e.g. the attacker's) key.
        let (_, other) = keys();
        let err = verify_feed(&bytes, &other, &chk(&cur, None)).expect_err("wrong key");
        assert!(matches!(err, UpdateError::Signature(_)), "{err:?}");
        // A signature made for another kind of document does not verify as a feed.
        let b = serde_json::to_value(body("0.2.0")).expect("value");
        // Signed with the publisher-manifest tag instead of the feed tag.
        let mut input = b"NDM-MANIFEST-V1\0".to_vec();
        input.extend(ndm_publisher::canon::canonicalize(&b).expect("canon"));
        let key_id = k.public().expect("public").key_id();
        let sigs: Vec<Value> = k
            .sign(&input)
            .expect("sign")
            .into_iter()
            .map(|s| json!({"alg": s.alg, "key_id": key_id, "sig": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&s.bytes)}))
            .collect();
        let forged = serde_json::to_vec(&json!({"body": b, "signatures": sigs})).expect("ser");
        let err = verify_feed(&forged, &pk, &chk(&cur, None)).expect_err("wrong tag");
        assert!(matches!(err, UpdateError::Signature(_)), "{err:?}");
        // No keys at all.
        let err = verify_feed(&bytes, &[], &chk(&cur, None)).expect_err("no keys");
        assert!(matches!(err, UpdateError::Signature(_)), "{err:?}");
    }

    #[test]
    fn expired_not_yet_valid_and_wrong_channel() {
        let (k, pk) = keys();
        let cur = v("0.1.0");
        let mut b = body("0.2.0");
        b.expires_at = NOW - 1;
        let err = verify_feed(&sign_feed(&b, &k).expect("sign"), &pk, &chk(&cur, None))
            .expect_err("expired");
        assert!(matches!(err, UpdateError::Expired(_)), "{err:?}");
        let mut b = body("0.2.0");
        b.released_at = NOW + 3_600;
        b.expires_at = NOW + 7_200;
        let err = verify_feed(&sign_feed(&b, &k).expect("sign"), &pk, &chk(&cur, None))
            .expect_err("future");
        assert!(matches!(err, UpdateError::Expired(_)), "{err:?}");
        let mut b = body("0.2.0");
        b.channel = "beta".into();
        let err = verify_feed(&sign_feed(&b, &k).expect("sign"), &pk, &chk(&cur, None))
            .expect_err("channel");
        assert!(matches!(err, UpdateError::Malformed(_)), "{err:?}");
    }

    #[test]
    fn a_feed_older_than_one_seen_is_a_rollback() {
        let (k, pk) = keys();
        let cur = v("0.1.0");
        let seen = v("0.3.0");
        let bytes = sign_feed(&body("0.2.0"), &k).expect("sign");
        let err = verify_feed(&bytes, &pk, &chk(&cur, Some(&seen))).expect_err("rollback");
        assert!(matches!(err, UpdateError::Downgrade { .. }), "{err:?}");
        // The same version again is fine, and so is an older feed than the running app
        // (it is just not newer).
        let again = sign_feed(&body("0.3.0"), &k).expect("sign");
        assert!(verify_feed(&again, &pk, &chk(&cur, Some(&seen))).is_ok());
        let running = v("0.5.0");
        let ok = verify_feed(&bytes, &pk, &chk(&running, None)).expect("older is valid");
        assert!(!ok.is_newer_than(&running));
    }

    #[test]
    fn urls_sizes_and_hashes_are_checked() {
        let (k, pk) = keys();
        let cur = v("0.1.0");
        let mutate = |f: &dyn Fn(&mut FeedBody)| {
            let mut b = body("0.2.0");
            f(&mut b);
            verify_feed(&sign_feed(&b, &k).expect("sign"), &pk, &chk(&cur, None))
        };
        for f in [
            &(|b: &mut FeedBody| b.artifacts[0].url = "http://updates.example/a".into())
                as &dyn Fn(&mut FeedBody),
            &|b| b.artifacts[0].url = "https://user:pw@updates.example/a".into(),
            &|b| b.artifacts[0].url = "ftp://updates.example/a".into(),
            &|b| b.artifacts[0].url = "file:///etc/passwd".into(),
            &|b| b.notes_url = "http://example.org/notes".into(),
            &|b| b.artifacts[0].size = 0,
            &|b| b.artifacts[0].size = MAX_ARTIFACT_BYTES + 1,
            &|b| b.artifacts[0].sha256 = "A".repeat(64),
            &|b| b.artifacts[0].blake3 = "ab".into(),
            &|b| b.version = "not-a-version".into(),
            &|b| b.schema = "ndm-update/2".into(),
        ] {
            let err = mutate(f).expect_err("rejected");
            assert!(matches!(err, UpdateError::Malformed(_)), "{err:?}");
        }
    }

    #[test]
    fn duplicate_keys_and_floats_are_refused_by_the_strict_parser() {
        let (_, pk) = keys();
        let cur = v("0.1.0");
        let err = verify_feed(
            br#"{"body":{"a":1,"a":2},"signatures":[]}"#,
            &pk,
            &chk(&cur, None),
        )
        .expect_err("dup");
        assert!(matches!(err, UpdateError::Malformed(_)), "{err:?}");
    }
}
