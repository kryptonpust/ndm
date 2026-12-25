//! File checks end to end: a local server that is both the download site and the place
//! a manifest or checksum files may be (plain HTTP through the test-only switch;
//! production only ever builds `https://` URLs), real hybrid signatures from ephemeral
//! keys, the real engine and store.
#![allow(missing_docs)]

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use common::{Behavior, Fixture, Harness, pattern, request, sha256_hex, test_config};
use ndm_engine::{Engine, FileChecksConfig, JobOutcome};
use ndm_publisher::{SigningKeys, key_entry, serial_key, sign_manifest, sign_rotation};
use ndm_types::{CheckSource, Cookies, PublisherCheck, Receipt};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha512};

enum Reply {
    Body(Vec<u8>),
    Status(u16),
    Redirect(String),
    Slow(Duration),
}

/// What the site answers for the paths other than `/file`, and what it was asked.
#[derive(Default)]
struct Site {
    replies: Mutex<HashMap<String, Reply>>,
    log: Mutex<Vec<(String, HeaderMap)>>,
}

impl Site {
    fn put(&self, path: &str, r: Reply) {
        self.replies
            .lock()
            .expect("lock")
            .insert(path.to_string(), r);
    }
    fn body(&self, path: &str, data: impl AsRef<[u8]>) {
        self.put(path, Reply::Body(data.as_ref().to_vec()));
    }
    fn count(&self, prefix: &str) -> usize {
        self.log
            .lock()
            .expect("lock")
            .iter()
            .filter(|(p, _)| p.starts_with(prefix))
            .count()
    }
    fn total(&self) -> usize {
        self.log.lock().expect("lock").len()
    }
}

async fn site_handler(State(s): State<Arc<Site>>, uri: Uri, headers: HeaderMap) -> Response {
    s.log
        .lock()
        .expect("lock")
        .push((uri.path().to_string(), headers));
    let reply = match s.replies.lock().expect("lock").get(uri.path()) {
        None => Reply::Status(404),
        Some(Reply::Body(b)) => Reply::Body(b.clone()),
        Some(Reply::Status(c)) => Reply::Status(*c),
        Some(Reply::Redirect(u)) => Reply::Redirect(u.clone()),
        Some(Reply::Slow(d)) => Reply::Slow(*d),
    };
    match reply {
        Reply::Body(b) => b.into_response(),
        Reply::Status(c) => StatusCode::from_u16(c).expect("status").into_response(),
        Reply::Redirect(u) => (StatusCode::FOUND, [(header::LOCATION, u)]).into_response(),
        Reply::Slow(d) => {
            tokio::time::sleep(d).await;
            "late".into_response()
        }
    }
}

struct Rig {
    fx: Arc<Fixture>,
    site: Arc<Site>,
    data: Vec<u8>,
}

impl Rig {
    async fn start() -> Self {
        let site = Arc::new(Site::default());
        let data = pattern(300_000, 5);
        let extra = Router::new()
            .fallback(site_handler)
            .with_state(site.clone());
        let fx = Fixture::start_with_routes(vec![data.clone()], Behavior::default(), extra).await;
        Self { fx, site, data }
    }

    /// `127.0.0.1:port`, the name pins and results use.
    fn domain(&self) -> String {
        self.fx.addr.to_string()
    }

    fn entry(&self) -> Value {
        json!({
            "path": "/file", "size": self.data.len(),
            "sha256": sha256_hex(&self.data),
            "blake3": blake3::hash(&self.data).to_hex().to_string(),
        })
    }

    fn manifest(&self, k: &SigningKeys, serial: u64, files: &Value) -> Vec<u8> {
        let body = self.body(serial, files);
        serde_json::to_vec(&sign_manifest(&body, k, None).expect("sign")).expect("json")
    }

    fn body(&self, serial: u64, files: &Value) -> Value {
        let now = ndm_publisher::system_now();
        json!({
            "schema": "ndm-manifest/1",
            "publisher": {"name": "Test Site", "domain": self.domain()},
            "serial": serial, "issued_at": now - 60, "expires_at": now + 86_400 * 30,
            "files": files,
        })
    }

    fn serve_manifest(&self, k: &SigningKeys, serial: u64) {
        self.site.body(
            "/.well-known/ndm-manifest.json",
            self.manifest(k, serial, &json!([self.entry()])),
        );
    }
}

fn keys() -> SigningKeys {
    SigningKeys::generate().expect("keys")
}

fn key_id(k: &SigningKeys) -> String {
    k.public().expect("pk").key_id()
}

fn config() -> ndm_engine::EngineConfig {
    let mut cfg = test_config();
    cfg.file_checks = FileChecksConfig {
        allow_insecure_http: true,
        ..FileChecksConfig::default()
    };
    cfg
}

async fn download(r: &Rig, h: &Harness) -> Receipt {
    download_n(r, h, 0).await
}

async fn download_n(r: &Rig, h: &Harness, n: u32) -> Receipt {
    let req = request(&r.fx.url("/file"), &h.out_n(n), 2);
    let JobOutcome::Done(receipt) = h.download(&req).await else {
        panic!("the download must finish whatever the checks say")
    };
    assert_eq!(std::fs::read(&receipt.path).expect("file"), r.data);
    receipt
}

fn check(r: &Receipt) -> &PublisherCheck {
    r.publisher.as_ref().expect("a check result")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_manifest_is_trusted_on_first_use_and_stored() {
    let r = Rig::start().await;
    let k = keys();
    r.serve_manifest(&k, 1);
    let h = Harness::new(config());
    let receipt = download(&r, &h).await;
    let PublisherCheck::SiteSigned {
        domain,
        key_id: kid,
        first_seen,
    } = check(&receipt).clone()
    else {
        panic!("expected site_signed, got {:?}", receipt.publisher)
    };
    assert_eq!((domain.as_str(), kid), (r.domain().as_str(), key_id(&k)));
    assert!((first_seen - ndm_publisher::system_now()).abs() < 60);
    // Persisted on the stored receipt, and the key is pinned in the store.
    let stored = h
        .store
        .get_receipt(receipt.job_id)
        .expect("get")
        .expect("receipt");
    assert_eq!(stored.publisher, receipt.publisher);
    let pin = h
        .store
        .get_setting(&format!("filecheck.pin.{}", r.domain()))
        .expect("setting")
        .expect("a pin");
    assert!(pin.contains(&key_id(&k)), "{pin}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pin_survives_a_restart_and_a_new_key_is_reported_not_trusted() {
    let r = Rig::start().await;
    let (old, new) = (keys(), keys());
    r.serve_manifest(&old, 1);
    let h = Harness::new(config());
    let first = download(&r, &h).await;
    assert_eq!(check(&first).tag(), "site_signed");

    // "Restart": a new engine over the same database.
    drop(h.engine);
    let engine = Engine::new(config(), h.store.clone()).expect("engine");

    // The site now signs with another key and gives no handover.
    r.serve_manifest(&new, 2);
    let again = engine
        .recheck_file(first.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    assert_eq!(
        check(&again),
        &PublisherCheck::KeyChanged {
            domain: r.domain(),
            new_key_id: key_id(&new)
        }
    );
    // Nothing was blocked or changed, and the old pin still stands.
    assert!(first.path.exists());
    r.serve_manifest(&old, 3);
    let back = engine
        .recheck_file(first.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    assert_eq!(check(&back).tag(), "site_signed");

    // The person says to trust the new key: it replaces the pin (and its serials restart).
    r.serve_manifest(&new, 1);
    let trusted = engine
        .recheck_file(first.job_id, Some(&key_id(&new)))
        .await
        .expect("recheck")
        .expect("some");
    assert_eq!(check(&trusted).tag(), "site_signed");
    let stored = h
        .store
        .get_receipt(first.job_id)
        .expect("get")
        .expect("receipt");
    assert_eq!(stored.publisher, trusted.publisher);
    assert_eq!(
        h.store
            .get_setting(&serial_key(&r.domain()))
            .expect("setting")
            .as_deref(),
        Some("1")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rotation_signed_by_the_pinned_key_is_accepted() {
    let r = Rig::start().await;
    let (old, new) = (keys(), keys());
    r.serve_manifest(&old, 1);
    let h = Harness::new(config());
    let first = download(&r, &h).await;
    assert_eq!(check(&first).tag(), "site_signed");

    let now = ndm_publisher::system_now();
    let rot = sign_rotation(
        &json!({
            "schema": "ndm-key-rotation/1", "domain": r.domain(),
            "old_key_id": key_id(&old),
            "new_key": serde_json::to_value(key_entry(&new.public().expect("pk"), None)).expect("v"),
            "issued_at": now - 60, "expires_at": now + 86_400 * 30,
        }),
        &old,
    )
    .expect("rotation");
    let file = sign_manifest(&r.body(2, &json!([r.entry()])), &new, Some(&rot)).expect("m");
    r.site.body(
        "/.well-known/ndm-manifest.json",
        serde_json::to_vec(&file).expect("json"),
    );
    let again = h
        .engine
        .recheck_file(first.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    assert!(
        matches!(check(&again), PublisherCheck::SiteSigned { key_id: k, .. } if *k == key_id(&new)),
        "{:?}",
        again.publisher
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_manifest_than_one_already_seen_is_refused_even_after_a_restart() {
    let r = Rig::start().await;
    let k = keys();
    r.serve_manifest(&k, 5);
    let h = Harness::new(config());
    let first = download(&r, &h).await;
    assert_eq!(check(&first).tag(), "site_signed");
    drop(h.engine);
    let engine = Engine::new(config(), h.store.clone()).expect("engine");
    r.serve_manifest(&k, 4);
    let again = engine
        .recheck_file(first.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    match check(&again) {
        PublisherCheck::CheckFailed { reason, .. } => assert!(reason.contains("older"), "{reason}"),
        other => panic!("expected a rollback refusal, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_different_file_under_a_listed_path_is_a_mismatch_and_kept() {
    let r = Rig::start().await;
    let k = keys();
    let other = pattern(300_000, 6);
    let entry = json!({
        "path": "/file", "size": other.len(), "sha256": sha256_hex(&other),
        "blake3": blake3::hash(&other).to_hex().to_string(),
    });
    r.site.body(
        "/.well-known/ndm-manifest.json",
        r.manifest(&k, 1, &json!([entry])),
    );
    let h = Harness::new(config());
    let receipt = download(&r, &h).await; // asserts the file is still there, intact
    match check(&receipt) {
        PublisherCheck::Mismatch {
            domain,
            source,
            detail,
        } => {
            assert_eq!(domain, &r.domain());
            assert_eq!(*source, CheckSource::SiteManifest);
            assert!(detail.contains("SHA-256"), "{detail}");
        }
        other => panic!("expected mismatch, got {other:?}"),
    }
    assert!(
        h.store
            .get_job(receipt.job_id)
            .expect("job")
            .state
            .is_terminal()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_checksum_file_does_not_stand_in_for_the_manifest_of_a_pinned_site() {
    let r = Rig::start().await;
    let k = keys();
    r.serve_manifest(&k, 1);
    let h = Harness::new(config());
    let first = download(&r, &h).await;
    assert_eq!(check(&first).tag(), "site_signed");

    // Someone who controls the server removes the manifest and publishes a checksum
    // for whatever file they put there: that must not earn the check mark.
    r.site
        .put("/.well-known/ndm-manifest.json", Reply::Status(404));
    r.site
        .body("/file.sha256", format!("{}  file\n", sha256_hex(&r.data)));
    let second = download_n(&r, &h, 1).await;
    match check(&second) {
        PublisherCheck::CheckFailed { reason, .. } => {
            assert!(reason.contains("no longer serves"), "{reason}")
        }
        other => panic!("expected check_failed, got {other:?}"),
    }
    assert!(!check(&second).is_match());
    let again = h
        .engine
        .recheck_file(first.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    assert_eq!(check(&again).tag(), "check_failed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signed_manifest_that_does_not_mention_the_file_says_nothing() {
    let r = Rig::start().await;
    r.site.body(
        "/.well-known/ndm-manifest.json",
        r.manifest(
            &keys(),
            1,
            &json!([{"path": "/else", "size": 1,
            "sha256": "a".repeat(64), "blake3": "b".repeat(64)}]),
        ),
    );
    let h = Harness::new(config());
    assert_eq!(check(&download(&r, &h).await), &PublisherCheck::Nothing);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_checksum_file_beside_the_download_matches_or_mismatches() {
    let r = Rig::start().await;
    let sum = sha256_hex(&r.data);
    r.site.body("/file.sha256", format!("{sum}  file\n"));
    let h = Harness::new(config());
    let receipt = download(&r, &h).await;
    assert_eq!(
        check(&receipt),
        &PublisherCheck::ChecksumMatch {
            domain: r.domain(),
            algo: "sha256".into(),
            source_url: format!("http://{}/file.sha256", r.domain()),
        }
    );

    // Another file lists a different digest for this name.
    let r = Rig::start().await;
    r.site
        .body("/SHA256SUMS", format!("{}  file\n", "1".repeat(64)));
    let h = Harness::new(config());
    let receipt = download(&r, &h).await;
    assert!(
        matches!(check(&receipt), PublisherCheck::Mismatch { source: CheckSource::ChecksumFile, detail, .. }
            if detail.contains("SHA-256 in SHA256SUMS")),
        "{:?}",
        receipt.publisher
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sha512_file_is_computed_from_the_finished_file() {
    let r = Rig::start().await;
    let sum = hex::encode(Sha512::digest(&r.data));
    r.site.body("/file.sha512", format!("{sum}  file\n"));
    let h = Harness::new(config());
    let receipt = download(&r, &h).await;
    assert!(
        matches!(check(&receipt), PublisherCheck::ChecksumMatch { algo, .. } if algo == "sha512"),
        "{:?}",
        receipt.publisher
    );
    // A wrong one is a mismatch; a file that changed on disk is "couldn't check".
    r.site
        .body("/file.sha512", format!("{}  file\n", "2".repeat(128)));
    let again = h
        .engine
        .recheck_file(receipt.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    assert_eq!(check(&again).tag(), "mismatch");
    r.site.body("/file.sha512", format!("{sum}  file\n"));
    std::fs::write(&receipt.path, b"edited afterwards").expect("edit");
    let changed = h
        .engine
        .recheck_file(receipt.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    assert!(
        matches!(check(&changed), PublisherCheck::CheckFailed { reason, .. } if reason.contains("changed")),
        "{:?}",
        changed.publisher
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_name_that_is_not_listed_and_html_pages_say_nothing() {
    let r = Rig::start().await;
    r.site
        .body("/SHA256SUMS", format!("{}  another-file\n", "3".repeat(64)));
    r.site
        .body("/file.sha256", "<html><body>Not found</body></html>");
    let h = Harness::new(config());
    assert_eq!(check(&download(&r, &h).await), &PublisherCheck::Nothing);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_files_are_remembered_a_day_and_check_again_asks_anyway() {
    let r = Rig::start().await;
    let h = Harness::new(config());
    let first = download_n(&r, &h, 0).await;
    assert_eq!(check(&first), &PublisherCheck::Nothing);
    // One manifest request and the four checksum candidates.
    assert_eq!(r.site.count("/.well-known/"), 1);
    assert_eq!(
        r.site.total(),
        5,
        "{:?}",
        r.site
            .log
            .lock()
            .expect("lock")
            .iter()
            .map(|e| e.0.clone())
            .collect::<Vec<_>>()
    );
    // The same site again: remembered, so only what was not asked before.
    let second = download_n(&r, &h, 1).await;
    assert_eq!(check(&second), &PublisherCheck::Nothing);
    assert_eq!(
        r.site.count("/.well-known/"),
        1,
        "no manifest request again"
    );
    // The other two shared names were never asked: they come now (two requests, the
    // sidecars for this name were remembered, the first four names were all missing).
    assert_eq!(r.site.total(), 5 + 2);
    // A person asking again asks everything again.
    let before = r.site.total();
    r.serve_manifest(&keys(), 1);
    let again = h
        .engine
        .recheck_file(first.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    assert_eq!(check(&again).tag(), "site_signed");
    assert!(r.site.total() >= before + 1 + 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switched_off_checks_make_no_requests_and_can_be_switched_on_later() {
    let r = Rig::start().await;
    r.site
        .body("/file.sha256", format!("{}  file\n", sha256_hex(&r.data)));
    let mut cfg = config();
    cfg.file_checks.site_manifest = false;
    cfg.file_checks.checksum_files = false;
    let h = Harness::new(cfg);
    let receipt = download(&r, &h).await;
    assert_eq!(receipt.publisher, None);
    assert_eq!(r.site.total(), 0, "no traffic when both checks are off");
    assert!(!h.engine.file_checks_enabled());
    assert_eq!(
        h.engine
            .recheck_file(receipt.job_id, None)
            .await
            .expect("recheck"),
        None
    );
    // Only the checksum files on: no manifest request.
    h.engine.set_file_checks(false, true);
    let again = h
        .engine
        .recheck_file(receipt.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    assert_eq!(check(&again).tag(), "checksum_match");
    assert_eq!(r.site.count("/.well-known/"), 0);
    // Only the manifest on: no checksum request.
    let before = r.site.count("/file.sha");
    h.engine.set_file_checks(true, false);
    h.engine
        .recheck_file(receipt.job_id, None)
        .await
        .expect("recheck");
    assert_eq!(r.site.count("/file.sha"), before);
    assert_eq!(r.site.count("/.well-known/"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plain_http_is_never_checked_in_production() {
    let r = Rig::start().await;
    r.serve_manifest(&keys(), 1);
    r.site
        .body("/file.sha256", format!("{}  file\n", sha256_hex(&r.data)));
    let h = Harness::new(test_config()); // allow_insecure_http is off
    let receipt = download(&r, &h).await;
    assert_eq!(receipt.publisher, None);
    assert_eq!(r.site.total(), 0);
    assert_eq!(
        h.engine
            .recheck_file(receipt.job_id, None)
            .await
            .expect("recheck"),
        None
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_redirect_to_another_host_is_not_followed() {
    let r = Rig::start().await;
    // Another "host" (another port counts as another site) that must never be asked.
    let other = Arc::new(Site::default());
    other.body("/.well-known/ndm-manifest.json", "{}");
    other.body("/file.sha256", "x");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let other_addr = listener.local_addr().expect("addr");
    let app = Router::new()
        .fallback(site_handler)
        .with_state(other.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    for p in ["/.well-known/ndm-manifest.json", "/file.sha256"] {
        r.site
            .put(p, Reply::Redirect(format!("http://{other_addr}{p}")));
    }
    let h = Harness::new(config());
    let receipt = download(&r, &h).await;
    assert_eq!(check(&receipt), &PublisherCheck::Nothing);
    assert_eq!(other.total(), 0, "the other host got no request");
    // Asked again by a person, the refusal is said in words.
    let again = h
        .engine
        .recheck_file(receipt.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    match check(&again) {
        PublisherCheck::CheckFailed { reason, .. } => {
            assert!(reason.contains("another host"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(other.total(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_redirect_that_stays_on_the_host_is_followed() {
    let r = Rig::start().await;
    r.site.put(
        "/.well-known/ndm-manifest.json",
        Reply::Redirect("/moved/manifest.json".into()),
    );
    let k = keys();
    r.site.body(
        "/moved/manifest.json",
        r.manifest(&k, 1, &json!([r.entry()])),
    );
    let h = Harness::new(config());
    assert_eq!(check(&download(&r, &h).await).tag(), "site_signed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_cookies_and_no_user_info_leave_with_a_check() {
    let r = Rig::start().await;
    r.site.body("/file.sha256", "not a checksum");
    let h = Harness::new(config());
    let mut req = request(&r.fx.url("/file"), &h.out(), 2);
    req.cookies = Cookies::from_header("sid=SECRET-SESSION; theme=dark");
    let JobOutcome::Done(receipt) = h.download(&req).await else {
        panic!("must finish")
    };
    assert!(receipt.publisher.is_some());
    let log = r.site.log.lock().expect("lock");
    assert!(!log.is_empty());
    for (path, headers) in log.iter() {
        assert!(
            !headers.contains_key(header::COOKIE),
            "cookie sent to {path}"
        );
        assert!(!headers.contains_key(header::AUTHORIZATION), "{path}");
        assert!(
            headers
                .get(header::USER_AGENT)
                .is_some_and(|v| v.to_str().is_ok_and(|s| s.starts_with("ndm/"))),
            "{path}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_files_are_ignored_and_said_when_asked() {
    let r = Rig::start().await;
    r.site
        .body("/.well-known/ndm-manifest.json", vec![b' '; (1 << 20) + 1]);
    r.site.body("/file.sha256", vec![b'a'; (1 << 20) + 1]);
    let h = Harness::new(config());
    let receipt = download(&r, &h).await;
    assert_eq!(check(&receipt), &PublisherCheck::Nothing);
    let again = h
        .engine
        .recheck_file(receipt.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    assert!(
        matches!(check(&again), PublisherCheck::CheckFailed { reason, .. } if reason.contains("too large")),
        "{:?}",
        again.publisher
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_host_is_given_up_on_after_ten_seconds() {
    let r = Rig::start().await;
    for p in ["/.well-known/ndm-manifest.json", "/file.sha256"] {
        r.site.put(p, Reply::Slow(Duration::from_secs(60)));
    }
    let h = Harness::new(config());
    let t = std::time::Instant::now();
    let receipt = download(&r, &h).await;
    let took = t.elapsed();
    assert!(took < Duration::from_secs(30), "{took:?}");
    assert_eq!(check(&receipt), &PublisherCheck::Nothing);
    let again = h
        .engine
        .recheck_file(receipt.job_id, None)
        .await
        .expect("recheck")
        .expect("some");
    assert!(
        matches!(check(&again), PublisherCheck::CheckFailed { reason, .. } if reason.contains("timed out")),
        "{:?}",
        again.publisher
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receipts_of_earlier_builds_still_deserialize() {
    let r = Rig::start().await;
    let h = Harness::new(config());
    let receipt = download(&r, &h).await;
    let mut v = serde_json::to_value(&receipt).expect("json");
    for (old, tag) in [
        (
            json!({"status": "not_listed", "domain": "example.org"}),
            "none",
        ),
        (
            json!({"status": "verified", "publisher": "Example Org", "domain": "example.org", "key_id": "k1-x"}),
            "verified",
        ),
        (
            json!({"status": "mismatch", "publisher": "Example Org", "domain": "example.org", "key_id": "k1-x", "detail": "d"}),
            "mismatch",
        ),
        (
            json!({"status": "check_failed", "domain": "example.org", "reason": "r"}),
            "check_failed",
        ),
    ] {
        v["publisher"] = old;
        let back: Receipt = serde_json::from_value(v.clone()).expect("old receipt");
        assert_eq!(back.publisher.expect("check").tag(), tag);
    }
    v.as_object_mut().expect("object").remove("publisher");
    let back: Receipt = serde_json::from_value(v).expect("receipt without a check");
    assert_eq!(back.publisher, None);
}
