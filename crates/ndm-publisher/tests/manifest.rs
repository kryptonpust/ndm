//! Site manifests: verification rules, trust on first use, key continuity, rollback.
//! Keys are generated per test (no private key is stored anywhere in the repository).

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ndm_publisher::{
    Download, FetchError, Fetched, Fetcher, Match, MemoryPins, MemorySerials, PinStore,
    PublisherError, SerialStore, SigningKeys, SiteChecker, SiteOutcome, Tag, Trust, key_entry,
    match_download, pin_after, serial_key, sign_body, sign_manifest, sign_rotation,
    verify_manifest,
};
use serde_json::{Value, json};
use url::Url;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B3: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn keys() -> SigningKeys {
    SigningKeys::generate().expect("keygen")
}

fn key_id(k: &SigningKeys) -> String {
    k.public().expect("public").key_id()
}

fn bytes(v: &Value) -> Vec<u8> {
    serde_json::to_vec_pretty(v).expect("json")
}

fn manifest_body(serial: u64) -> Value {
    json!({
        "schema": "ndm-manifest/1",
        "publisher": {"name": "Example Org", "domain": "example.org"},
        "serial": serial,
        "issued_at": NOW - DAY,
        "expires_at": NOW + 30 * DAY,
        "files": [
            {"path": "/releases/tool.tar", "size": 100, "sha256": SHA, "blake3": B3},
            {"url": "https://dl.example.org/os.iso", "size": 5, "sha256": SHA, "blake3": B3,
             "mirrors": ["https://mirror.example.net/os.iso"]},
        ],
    })
}

fn manifest_with(k: &SigningKeys, body: &Value) -> Vec<u8> {
    bytes(&sign_manifest(body, k, None).expect("sign"))
}

fn rotation_statement(old: &SigningKeys, new: &SigningKeys, expires: i64) -> Value {
    json!({
        "schema": "ndm-key-rotation/1",
        "domain": "example.org",
        "old_key_id": key_id(old),
        "new_key": serde_json::to_value(key_entry(&new.public().expect("pk"), None)).expect("v"),
        "issued_at": NOW - DAY,
        "expires_at": expires,
    })
}

fn rotated_manifest(old: &SigningKeys, new: &SigningKeys, serial: u64) -> Vec<u8> {
    let rot = sign_rotation(&rotation_statement(old, new, NOW + 60 * DAY), old).expect("rot");
    bytes(&sign_manifest(&manifest_body(serial), new, Some(&rot)).expect("m"))
}

/// Remove the signature entries of one algorithm.
fn without_alg(file: &[u8], alg: &str) -> Vec<u8> {
    let mut v: Value = serde_json::from_slice(file).expect("json");
    v["signatures"]
        .as_array_mut()
        .expect("sigs")
        .retain(|s| s["alg"] != alg);
    bytes(&v)
}

/// Flip one character of the signature of one algorithm.
fn corrupt_alg(file: &[u8], alg: &str) -> Vec<u8> {
    let mut v: Value = serde_json::from_slice(file).expect("json");
    for s in v["signatures"].as_array_mut().expect("sigs") {
        if s["alg"] == alg {
            let sig = s["sig"].as_str().expect("sig").to_string();
            let mut c: Vec<char> = sig.chars().collect();
            c[10] = if c[10] == 'A' { 'B' } else { 'A' };
            s["sig"] = Value::String(c.into_iter().collect());
        }
    }
    bytes(&v)
}

fn verify(file: &[u8]) -> Result<ndm_publisher::VerifiedManifest, PublisherError> {
    verify_manifest(file, "example.org", None, NOW)
}

// ---- verification -------------------------------------------------------------

#[test]
fn a_good_manifest_verifies_and_carries_its_own_key() {
    let k = keys();
    let m = verify(&manifest_with(&k, &manifest_body(7))).expect("verifies");
    assert_eq!(m.key.key_id, key_id(&k));
    assert_eq!((m.serial, m.trust, m.files.len()), (7, Trust::FirstUse, 2));
}

#[test]
fn each_signature_alone_fails() {
    let good = manifest_with(&keys(), &manifest_body(7));
    for alg in ["ed25519", "ml-dsa-65"] {
        assert!(
            matches!(
                verify(&without_alg(&good, alg)),
                Err(PublisherError::MissingSignature(a)) if a == alg
            ),
            "{alg} missing"
        );
        assert!(
            matches!(
                verify(&corrupt_alg(&good, alg)),
                Err(PublisherError::BadSignature(a)) if a == alg
            ),
            "{alg} corrupt"
        );
    }
}

#[test]
fn a_signature_from_two_different_keys_is_rejected() {
    // Ed25519 from key A, ML-DSA from key B: neither key has both signatures.
    let (a, b) = (keys(), keys());
    let body = manifest_body(7);
    let mut m = sign_manifest(&body, &a, None).expect("a");
    m["signatures"][1] = sign_manifest(&body, &b, None).expect("b")["signatures"][1].clone();
    assert!(verify(&bytes(&m)).is_err());
}

#[test]
fn a_manifest_without_its_key_or_with_someone_elses_is_rejected() {
    let k = keys();
    let mut v: Value = serde_json::from_slice(&manifest_with(&k, &manifest_body(7))).expect("v");
    let key = v["key"].take();
    assert!(matches!(
        verify(&bytes(&v)),
        Err(PublisherError::Malformed(_))
    ));
    // Another real key in the slot: the signatures name a different key id.
    v["key"] = serde_json::to_value(key_entry(&keys().public().expect("pk"), None)).expect("v");
    assert!(matches!(
        verify(&bytes(&v)),
        Err(PublisherError::Malformed(_))
    ));
    // The right key id with other bytes: the id is derived, so it does not match.
    let other = serde_json::to_value(key_entry(&keys().public().expect("pk"), None)).expect("v");
    v["key"] = key;
    v["key"]["ed25519"] = other["ed25519"].clone();
    assert!(verify(&bytes(&v)).is_err());
}

#[test]
fn tampering_with_the_body_breaks_the_signatures() {
    let mut v: Value =
        serde_json::from_slice(&manifest_with(&keys(), &manifest_body(7))).expect("v");
    v["body"]["files"][0]["size"] = json!(101);
    assert!(matches!(
        verify(&bytes(&v)),
        Err(PublisherError::BadSignature(_))
    ));
}

#[test]
fn a_signature_over_one_document_type_is_not_valid_as_another() {
    let k = keys();
    let body = manifest_body(9);
    let sigs = sign_body(Tag::KeyRotation, &body, &k).expect("sigs");
    let mut m = sign_manifest(&body, &k, None).expect("m");
    m["signatures"] = Value::Array(sigs);
    assert!(matches!(
        verify(&bytes(&m)),
        Err(PublisherError::BadSignature(_))
    ));
}

#[test]
fn key_order_and_whitespace_do_not_matter() {
    let file = manifest_with(&keys(), &manifest_body(7));
    let v: Value = serde_json::from_slice(&file).expect("v");
    let compact = serde_json::to_vec(&v).expect("compact");
    verify(&compact).expect("still verifies");
}

#[test]
fn duplicate_keys_floats_and_oversize_are_rejected() {
    let good = String::from_utf8(manifest_with(&keys(), &manifest_body(7))).expect("utf8");
    let dup = good.replacen("{", r#"{"serial_dup":1,"serial_dup":2,"#, 1);
    assert!(matches!(
        verify(dup.as_bytes()),
        Err(PublisherError::Malformed(_))
    ));
    let float = good.replace("\"size\": 100", "\"size\": 100.5");
    assert!(matches!(
        verify(float.as_bytes()),
        Err(PublisherError::Malformed(_))
    ));
    assert_eq!(
        verify(&vec![b' '; 2 << 20]).expect_err("too large"),
        PublisherError::TooLarge
    );
    assert!(verify(b"not json").is_err());
}

#[test]
fn expired_future_and_overlong_manifests_are_rejected() {
    let k = keys();
    let m = manifest_with(&k, &manifest_body(7));
    verify_manifest(&m, "example.org", None, NOW + 30 * DAY - 1).expect("not yet expired");
    assert_eq!(
        verify_manifest(&m, "example.org", None, NOW + 30 * DAY).expect_err("expired"),
        PublisherError::Expired
    );
    assert_eq!(
        verify_manifest(&m, "example.org", None, NOW - 2 * DAY).expect_err("future"),
        PublisherError::NotYetValid
    );
    let mut long = manifest_body(7);
    long["expires_at"] = json!(NOW + 500 * DAY);
    assert_eq!(
        verify(&manifest_with(&k, &long)).expect_err("overlong"),
        PublisherError::NotYetValid
    );
}

#[test]
fn a_manifest_for_another_domain_is_rejected() {
    let m = manifest_with(&keys(), &manifest_body(7));
    assert!(matches!(
        verify_manifest(&m, "other.example", None, NOW),
        Err(PublisherError::WrongDomain(d)) if d == "example.org"
    ));
}

#[test]
fn only_manifest_shaped_json_looks_like_a_manifest() {
    use ndm_publisher::looks_like_manifest;
    assert!(looks_like_manifest(&manifest_with(
        &keys(),
        &manifest_body(1)
    )));
    assert!(!looks_like_manifest(b"<html>not found</html>"));
    assert!(!looks_like_manifest(b"{}"));
    assert!(!looks_like_manifest(b"[]"));
    assert!(!looks_like_manifest(b""));
}

// ---- trust: pin, rotation, change ---------------------------------------------

fn pin_of(k: &SigningKeys) -> ndm_publisher::Pin {
    ndm_publisher::Pin {
        first_seen: NOW - 10 * DAY,
        keys: vec![key_entry(&k.public().expect("pk"), None)],
    }
}

#[test]
fn trust_is_first_use_pinned_rotated_or_changed() {
    let (old, new, stranger) = (keys(), keys(), keys());
    let pin = pin_of(&old);
    let go = |file: &[u8]| verify_manifest(file, "example.org", Some(&pin), NOW).expect("verifies");
    assert_eq!(
        go(&manifest_with(&old, &manifest_body(8))).trust,
        Trust::Pinned
    );
    assert_eq!(
        go(&rotated_manifest(&old, &new, 8)).trust,
        Trust::Rotated {
            old_key_id: key_id(&old)
        }
    );
    // No handover, or one signed by a key that is not pinned: a changed key.
    assert_eq!(
        go(&manifest_with(&new, &manifest_body(8))).trust,
        Trust::Changed
    );
    assert_eq!(
        go(&rotated_manifest(&stranger, &new, 8)).trust,
        Trust::Changed
    );
}

#[test]
fn a_bad_handover_is_a_changed_key() {
    let (old, new, third) = (keys(), keys(), keys());
    let pin = pin_of(&old);
    let trust = |rot: Value| {
        let file = bytes(&sign_manifest(&manifest_body(8), &new, Some(&rot)).expect("m"));
        verify_manifest(&file, "example.org", Some(&pin), NOW)
            .expect("the manifest itself verifies")
            .trust
    };
    // Expired statement.
    let st = rotation_statement(&old, &new, NOW - 1);
    assert_eq!(trust(sign_rotation(&st, &old).expect("r")), Trust::Changed);
    // Statement introduces a different key than the one that signed the manifest.
    let st = rotation_statement(&old, &third, NOW + 60 * DAY);
    assert_eq!(trust(sign_rotation(&st, &old).expect("r")), Trust::Changed);
    // Statement for another domain.
    let mut st = rotation_statement(&old, &new, NOW + 60 * DAY);
    st["domain"] = json!("evil.example");
    assert_eq!(trust(sign_rotation(&st, &old).expect("r")), Trust::Changed);
    // One signature of the statement missing.
    let st = rotation_statement(&old, &new, NOW + 60 * DAY);
    let mut rot = sign_rotation(&st, &old).expect("r");
    rot["signatures"]
        .as_array_mut()
        .expect("sigs")
        .retain(|s| s["alg"] != "ml-dsa-65");
    assert_eq!(trust(rot), Trust::Changed);
}

#[test]
fn rotation_is_one_step_deep() {
    // `new` was introduced by `old`; a later key vouched for only by `new` (which is
    // not pinned unless the pin was updated) is a changed key.
    let (old, new, newer) = (keys(), keys(), keys());
    let pin = pin_of(&old);
    let file = rotated_manifest(&new, &newer, 9);
    let m = verify_manifest(&file, "example.org", Some(&pin), NOW).expect("verifies");
    assert_eq!(m.trust, Trust::Changed);
}

#[test]
fn the_pin_after_a_manifest() {
    let (old, new) = (keys(), keys());
    let pin = pin_of(&old);
    let first = verify_manifest(
        &manifest_with(&old, &manifest_body(1)),
        "example.org",
        None,
        NOW,
    )
    .expect("m");
    let p = pin_after(None, &first, NOW);
    assert_eq!((p.first_seen, p.keys.len()), (NOW, 1));
    let again = verify_manifest(
        &manifest_with(&old, &manifest_body(2)),
        "example.org",
        Some(&pin),
        NOW,
    )
    .expect("m");
    assert_eq!(pin_after(Some(&pin), &again, NOW), pin, "unchanged");
    let rotated = verify_manifest(
        &rotated_manifest(&old, &new, 3),
        "example.org",
        Some(&pin),
        NOW,
    )
    .expect("m");
    let p = pin_after(Some(&pin), &rotated, NOW);
    assert_eq!(p.first_seen, pin.first_seen, "first seen is kept");
    assert_eq!(
        p.keys.iter().map(|k| k.key_id.clone()).collect::<Vec<_>>(),
        [key_id(&new)]
    );
}

// ---- matching -------------------------------------------------------------------

fn download<'a>(url: &'a Url, size: u64, sha: &'a str, b3: &'a str) -> Download<'a> {
    Download {
        requested_url: url,
        final_url: None,
        size,
        sha256: sha,
        blake3: b3,
        sha512: None,
    }
}

#[test]
fn matching_by_path_url_mirror_and_redirect() {
    let m = verify(&manifest_with(&keys(), &manifest_body(7))).expect("m");
    let u = |s: &str| Url::parse(s).expect("url");
    // A mirror URL listed for the iso, wrong size.
    let mirror = u("https://mirror.example.net/os.iso");
    assert!(matches!(
        match_download(&m, &download(&mirror, 6, SHA, B3)),
        Match::Mismatch(_)
    ));
    // Right bytes from an unlisted URL: still what the site signed.
    let anywhere = u("https://example.org/copy-of-tool.tar");
    assert_eq!(
        match_download(&m, &download(&anywhere, 100, SHA, B3)),
        Match::Verified
    );
    // Listed only after a redirect.
    let short = u("https://example.org/latest");
    let fin = u("https://example.org/releases/tool.tar");
    let d = Download {
        final_url: Some(&fin),
        ..download(&short, 7, SHA, B3)
    };
    assert!(matches!(match_download(&m, &d), Match::Mismatch(_)));
    // The redirect lands on another host: a path is the site's own, not that host's.
    let cdn = u("https://cdn.test/releases/tool.tar");
    let d = Download {
        final_url: Some(&cdn),
        ..download(&short, 7, SHA, B3)
    };
    assert_eq!(match_download(&m, &d), Match::NotListed);
    // Fragment and default port do not matter for url entries.
    let iso = u("https://dl.example.org:443/os.iso#frag");
    assert!(matches!(
        match_download(&m, &download(&iso, 4, SHA, B3)),
        Match::Mismatch(_)
    ));
}

// ---- the checker, with a scripted fetcher ----------------------------------------

type Reply = Result<Fetched, FetchError>;
type ReplyFn = Box<dyn Fn(Option<&str>) -> Reply + Send + Sync>;

/// Answers every request with the current reply and logs the requests.
struct Script {
    reply: Mutex<ReplyFn>,
    log: Mutex<Vec<(String, Option<String>)>>,
    versions: AtomicUsize,
}

impl Script {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            reply: Mutex::new(Box::new(|_| Err(FetchError::NotFound))),
            log: Mutex::new(Vec::new()),
            versions: AtomicUsize::new(0),
        })
    }
    /// Serve `file` under a fresh ETag (conditional requests for it answer 304).
    fn serve(&self, file: Vec<u8>) {
        let etag = format!("\"v{}\"", self.versions.fetch_add(1, Ordering::SeqCst) + 1);
        *self.reply.lock().expect("lock") = Box::new(move |sent| {
            if sent == Some(etag.as_str()) {
                Ok(Fetched::NotModified)
            } else {
                Ok(Fetched::Body {
                    bytes: file.clone(),
                    etag: Some(etag.clone()),
                })
            }
        });
    }
    fn fail(&self, e: FetchError) {
        *self.reply.lock().expect("lock") = Box::new(move |_| Err(e.clone()));
    }
    fn requests(&self) -> usize {
        self.log.lock().expect("lock").len()
    }
}

#[async_trait]
impl Fetcher for Script {
    async fn get(&self, url: &Url, etag: Option<&str>, _max: usize) -> Reply {
        self.log
            .lock()
            .expect("lock")
            .push((url.to_string(), etag.map(str::to_string)));
        (self.reply.lock().expect("lock"))(etag)
    }
}

struct Rig {
    script: Arc<Script>,
    pins: Arc<MemoryPins>,
    serials: Arc<MemorySerials>,
    now: Arc<AtomicI64>,
    checker: SiteChecker,
}

fn rig() -> Rig {
    let script = Script::new();
    let pins = Arc::new(MemoryPins::default());
    let serials = Arc::new(MemorySerials::default());
    let now = Arc::new(AtomicI64::new(NOW));
    let clock = {
        let now = now.clone();
        Arc::new(move || now.load(Ordering::SeqCst))
    };
    let checker = SiteChecker::new(script.clone(), serials.clone(), pins.clone(), clock);
    Rig {
        script,
        pins,
        serials,
        now,
        checker,
    }
}

fn listed() -> Url {
    Url::parse("https://example.org/releases/tool.tar").expect("url")
}

async fn check(r: &Rig, force: bool, trust: Option<&str>) -> SiteOutcome {
    let u = listed();
    r.checker
        .check(&download(&u, 100, SHA, B3), force, trust)
        .await
}

fn signed(k: &SigningKeys, first_seen: i64) -> SiteOutcome {
    SiteOutcome::Signed {
        key_id: key_id(k),
        first_seen,
    }
}

#[tokio::test]
async fn the_first_key_seen_is_pinned_and_the_same_key_is_fine_later() {
    let r = rig();
    let k = keys();
    r.script.serve(manifest_with(&k, &manifest_body(1)));
    assert_eq!(check(&r, false, None).await, signed(&k, NOW));
    let pin = r.pins.get("example.org").expect("pinned");
    assert_eq!(
        (pin.first_seen, pin.keys[0].key_id.clone()),
        (NOW, key_id(&k))
    );
    // Later, a new manifest (higher serial) with the same key: still ok, first_seen kept.
    r.now.store(NOW + DAY, Ordering::SeqCst);
    r.script.serve(manifest_with(&k, &manifest_body(2)));
    assert_eq!(check(&r, false, None).await, signed(&k, NOW));
    assert_eq!(r.serials.get(&serial_key("example.org")), Some(2));
}

#[tokio::test]
async fn a_new_key_without_a_handover_is_reported_and_the_pin_is_kept() {
    let r = rig();
    let (old, new) = (keys(), keys());
    r.script.serve(manifest_with(&old, &manifest_body(1)));
    check(&r, false, None).await;
    r.script.serve(manifest_with(&new, &manifest_body(2)));
    assert_eq!(
        check(&r, false, None).await,
        SiteOutcome::KeyChanged {
            new_key_id: key_id(&new)
        }
    );
    let pin = r.pins.get("example.org").expect("pin");
    assert_eq!(pin.keys[0].key_id, key_id(&old), "the pin is kept");
    // The serial of the untrusted manifest was not recorded either.
    assert_eq!(r.serials.get(&serial_key("example.org")), Some(1));
    // The old key still works.
    r.script.serve(manifest_with(&old, &manifest_body(3)));
    assert_eq!(check(&r, false, None).await, signed(&old, NOW));
}

#[tokio::test]
async fn a_valid_rotation_is_accepted_and_the_pin_moves_to_the_new_key() {
    let r = rig();
    let (old, new) = (keys(), keys());
    r.script.serve(manifest_with(&old, &manifest_body(1)));
    check(&r, false, None).await;
    r.now.store(NOW + DAY, Ordering::SeqCst);
    r.script.serve(rotated_manifest(&old, &new, 2));
    assert_eq!(check(&r, false, None).await, signed(&new, NOW));
    let pin = r.pins.get("example.org").expect("pin");
    assert_eq!(
        pin.keys
            .iter()
            .map(|k| k.key_id.clone())
            .collect::<Vec<_>>(),
        [key_id(&new)]
    );
    // The new key now signs on its own (no statement needed any more) ...
    r.script.serve(manifest_with(&new, &manifest_body(3)));
    assert_eq!(check(&r, false, None).await, signed(&new, NOW));
    // ... and the old one is now the stranger.
    r.script.serve(manifest_with(&old, &manifest_body(4)));
    assert_eq!(
        check(&r, false, None).await,
        SiteOutcome::KeyChanged {
            new_key_id: key_id(&old)
        }
    );
}

#[tokio::test]
async fn trusting_the_new_key_replaces_the_pin_and_resets_the_serial() {
    let r = rig();
    let (old, new) = (keys(), keys());
    r.script.serve(manifest_with(&old, &manifest_body(40)));
    check(&r, false, None).await;
    r.script.serve(manifest_with(&new, &manifest_body(1)));
    let want = key_id(&new);
    assert!(matches!(
        check(&r, true, None).await,
        SiteOutcome::KeyChanged { .. }
    ));
    // Naming some other key id trusts nothing.
    assert!(matches!(
        check(&r, true, Some("k1-someone-else")).await,
        SiteOutcome::KeyChanged { .. }
    ));
    r.now.store(NOW + 5 * DAY, Ordering::SeqCst);
    assert_eq!(
        check(&r, true, Some(&want)).await,
        signed(&new, NOW + 5 * DAY),
        "a trusted new key starts a new first-seen"
    );
    let pin = r.pins.get("example.org").expect("pin");
    assert_eq!(pin.keys.len(), 1);
    assert_eq!(pin.keys[0].key_id, want);
    // The serial floor restarted with the new key (1 < 40 would be a rollback).
    assert_eq!(r.serials.get(&serial_key("example.org")), Some(1));
    r.script.serve(manifest_with(&new, &manifest_body(2)));
    assert_eq!(check(&r, false, None).await, signed(&new, NOW + 5 * DAY));
}

#[tokio::test]
async fn an_older_manifest_than_one_already_seen_is_refused() {
    let r = rig();
    let k = keys();
    r.script.serve(manifest_with(&k, &manifest_body(5)));
    check(&r, false, None).await;
    r.script.serve(manifest_with(&k, &manifest_body(4)));
    match check(&r, false, None).await {
        SiteOutcome::Failed { reason, .. } => assert!(reason.contains("older"), "{reason}"),
        other => panic!("expected a rollback refusal, got {other:?}"),
    }
    // The same serial is fine (a re-publish).
    r.script.serve(manifest_with(&k, &manifest_body(5)));
    assert_eq!(check(&r, false, None).await, signed(&k, NOW));
}

#[tokio::test]
async fn a_bad_signature_is_a_failure_and_pins_nothing() {
    for alg in ["ed25519", "ml-dsa-65"] {
        let r = rig();
        let good = manifest_with(&keys(), &manifest_body(1));
        r.script.serve(corrupt_alg(&good, alg));
        match check(&r, false, None).await {
            SiteOutcome::Failed { reason, .. } => assert!(reason.contains("rejected"), "{reason}"),
            other => panic!("{alg}: {other:?}"),
        }
        assert!(r.pins.get("example.org").is_none(), "{alg}: nothing pinned");
        r.script.serve(without_alg(&good, alg));
        assert!(matches!(
            check(&r, false, None).await,
            SiteOutcome::Failed { .. }
        ));
        assert!(r.pins.get("example.org").is_none());
    }
}

#[tokio::test]
async fn mismatch_and_not_listed() {
    let r = rig();
    let k = keys();
    r.script.serve(manifest_with(&k, &manifest_body(1)));
    let u = listed();
    let wrong = r
        .checker
        .check(&download(&u, 101, SHA, B3), false, None)
        .await;
    assert!(matches!(wrong, SiteOutcome::Mismatch(d) if d.contains("100 bytes")));
    let other = Url::parse("https://example.org/else").expect("url");
    let none = r
        .checker
        .check(&download(&other, 1, "c".repeat(64).leak(), B3), false, None)
        .await;
    assert_eq!(none, SiteOutcome::Nothing);
}

#[tokio::test]
async fn no_manifest_is_silent_and_remembered_for_a_day() {
    let r = rig();
    // 404: nothing to say, and the host is not asked again for 24 h.
    assert_eq!(check(&r, false, None).await, SiteOutcome::Nothing);
    assert_eq!(r.script.requests(), 1);
    assert_eq!(check(&r, false, None).await, SiteOutcome::Nothing);
    assert_eq!(r.script.requests(), 1, "remembered");
    // A person asking again bypasses the memory.
    assert_eq!(check(&r, true, None).await, SiteOutcome::Nothing);
    assert_eq!(r.script.requests(), 2);
    r.now.store(NOW + 24 * 3600 - 1, Ordering::SeqCst);
    check(&r, false, None).await;
    assert_eq!(r.script.requests(), 2, "still remembered");
    r.now.store(NOW + 24 * 3600, Ordering::SeqCst);
    check(&r, false, None).await;
    assert_eq!(r.script.requests(), 3, "asked again after 24 h");
}

#[tokio::test]
async fn a_catch_all_page_is_no_manifest() {
    let r = rig();
    r.script
        .serve(b"<html><body>Page not found</body></html>".to_vec());
    assert_eq!(check(&r, false, None).await, SiteOutcome::Nothing);
    check(&r, false, None).await;
    assert_eq!(r.script.requests(), 1, "remembered like a 404");
}

#[tokio::test]
async fn fetch_trouble_is_said_only_when_asked_or_pinned() {
    let r = rig();
    r.script
        .fail(FetchError::Network("could not connect".into()));
    assert_eq!(check(&r, false, None).await, SiteOutcome::Nothing);
    r.script.fail(FetchError::Status(500));
    assert_eq!(check(&r, false, None).await, SiteOutcome::Nothing);
    match check(&r, true, None).await {
        SiteOutcome::Failed { reason, .. } => assert!(reason.contains("500"), "{reason}"),
        other => panic!("{other:?}"),
    }
    // A domain NDM has a pin for that stops serving its manifest is worth saying.
    let k = keys();
    r.script.serve(manifest_with(&k, &manifest_body(1)));
    check(&r, true, None).await;
    r.script.fail(FetchError::NotFound);
    match check(&r, false, None).await {
        SiteOutcome::Failed { reason, pinned } => {
            assert!(reason.contains("no longer serves"), "{reason}");
            assert!(pinned, "a pinned site's failure outranks a checksum match");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_etag_makes_the_next_request_conditional_and_expiry_is_rechecked() {
    let r = rig();
    let k = keys();
    r.script.serve(manifest_with(&k, &manifest_body(1)));
    check(&r, false, None).await;
    assert_eq!(check(&r, false, None).await, signed(&k, NOW));
    {
        let log = r.script.log.lock().expect("lock");
        assert_eq!(log[0].1, None);
        assert_eq!(log[1].1.as_deref(), Some("\"v1\""));
    }
    // The cached copy is used on a 304, and it expires like any other.
    r.now.store(NOW + 40 * DAY, Ordering::SeqCst);
    match check(&r, false, None).await {
        SiteOutcome::Failed { reason, .. } => assert!(reason.contains("expired"), "{reason}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn memory_stores_roundtrip() {
    let s = MemorySerials::default();
    assert_eq!(s.get("k"), None);
    s.put("k", 3);
    assert_eq!(s.get("k"), Some(3));
    let p = MemoryPins::default();
    assert!(p.get("d").is_none());
    p.put("d", &pin_of(&keys()));
    assert!(p.get("d").is_some());
}
