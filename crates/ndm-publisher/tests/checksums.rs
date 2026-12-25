//! Checksum files beside a download: formats, names, mismatches, request limits, the
//! 24 h memory of missing files, and how the two checks fold into one result.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ndm_publisher::{
    CheckOptions, Download, FetchError, Fetched, Fetcher, FileChecker, MemoryPins, MemorySerials,
    Sha512Source, SiteOutcome, SumsChecker, SumsOutcome, combine,
};
use ndm_types::{CheckSource, PublisherCheck};
use url::Url;

const NOW: i64 = 1_800_000_000;
const SHA256: &str = "9f2c41d3a5b6c7d8e9f00112233445566778899aabbccddeeff0011223344556";
const OTHER256: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const SHA512: &str = "ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12\
                      cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34";
const B3: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// Serves the files of a map (`path` -> body) and logs every request.
#[derive(Default)]
struct Site {
    files: Mutex<HashMap<String, Result<Vec<u8>, FetchError>>>,
    log: Mutex<Vec<String>>,
}

impl Site {
    fn with<P: AsRef<str>, B: AsRef<str>>(files: &[(P, B)]) -> Arc<Self> {
        let s = Arc::new(Self::default());
        for (p, b) in files {
            s.put(p.as_ref(), Ok(b.as_ref().as_bytes().to_vec()));
        }
        s
    }
    fn put(&self, path: &str, r: Result<Vec<u8>, FetchError>) {
        self.files.lock().expect("lock").insert(path.to_string(), r);
    }
    fn paths(&self) -> Vec<String> {
        self.log.lock().expect("lock").clone()
    }
}

#[async_trait]
impl Fetcher for Site {
    async fn get(&self, url: &Url, _etag: Option<&str>, max: usize) -> Result<Fetched, FetchError> {
        assert!(url.username().is_empty() && url.query().is_none(), "{url}");
        self.log.lock().expect("lock").push(url.path().to_string());
        match self.files.lock().expect("lock").get(url.path()) {
            None => Err(FetchError::NotFound),
            Some(Err(e)) => Err(e.clone()),
            Some(Ok(b)) if b.len() > max => Err(FetchError::TooLarge),
            Some(Ok(b)) => Ok(Fetched::Body {
                bytes: b.clone(),
                etag: None,
            }),
        }
    }
}

struct Sha512(Result<String, String>);

#[async_trait]
impl Sha512Source for Sha512 {
    async fn sha512(&self) -> Result<String, String> {
        self.0.clone()
    }
}

fn checker(site: &Arc<Site>) -> (SumsChecker, Arc<AtomicI64>) {
    let now = Arc::new(AtomicI64::new(NOW));
    let n = now.clone();
    (
        SumsChecker::new(site.clone(), Arc::new(move || n.load(Ordering::SeqCst))),
        now,
    )
}

fn url() -> Url {
    Url::parse("https://example.org/pub/tool-1.0.tar.gz").expect("url")
}

async fn run(
    c: &SumsChecker,
    sha256: &str,
    sha512: Option<&dyn Sha512Source>,
    force: bool,
) -> SumsOutcome {
    let u = url();
    let d = Download {
        requested_url: &u,
        final_url: None,
        size: 10,
        sha256,
        blake3: B3,
        sha512,
    };
    c.check(&d, force).await
}

fn matched(algo: &'static str, file: &str) -> SumsOutcome {
    SumsOutcome::Match {
        algo,
        source_url: format!("https://example.org/pub/{file}"),
    }
}

#[tokio::test]
async fn sidecar_files_in_every_format_match() {
    let cases: &[(&str, String)] = &[
        (
            "tool-1.0.tar.gz.sha256",
            format!("{SHA256}  tool-1.0.tar.gz\n"),
        ),
        (
            "tool-1.0.tar.gz.sha256",
            format!("{SHA256} *tool-1.0.tar.gz\n"),
        ),
        (
            "tool-1.0.tar.gz.sha256",
            format!("{}  ./tool-1.0.tar.gz\n", SHA256.to_uppercase()),
        ),
        (
            "tool-1.0.tar.gz.sha256",
            format!("SHA256 (tool-1.0.tar.gz) = {SHA256}\n"),
        ),
        ("tool-1.0.tar.gz.sha256", format!("{SHA256}\n")),
        ("tool-1.0.tar.gz.sha256sum", SHA256.to_string()),
    ];
    for (file, body) in cases {
        let site = Site::with(&[(&format!("/pub/{file}"), body)]);
        let (c, _) = checker(&site);
        assert_eq!(
            run(&c, SHA256, None, false).await,
            matched("sha256", file),
            "{body}"
        );
    }
}

#[tokio::test]
async fn shared_files_match_by_name_and_say_nothing_for_other_names() {
    let list = format!(
        "{OTHER256}  other.bin\n{SHA256}  tool-1.0.tar.gz\n# comment\n{OTHER256}  tool-1.0.tar.gz.sig\n"
    );
    for name in ["SHA256SUMS", "SHA512SUMS", "sha256sums.txt"] {
        let site = Site::with(&[(&format!("/pub/{name}"), &list)]);
        let (c, _) = checker(&site);
        // Candidates before the file are asked and found missing; the first that exists decides.
        let r = run(&c, SHA256, None, false).await;
        let tried = site.paths().len();
        if name == "SHA256SUMS" {
            assert_eq!(r, matched("sha256", name));
            assert_eq!(tried, 4, "three sidecars, then the shared file");
        } else {
            // Only four requests per check: the later names wait for a later check.
            assert_eq!(r, SumsOutcome::Nothing, "{name}");
            assert_eq!(tried, 4);
        }
    }
    // A name that is not listed: nothing is claimed.
    let site = Site::with(&[("/pub/SHA256SUMS", &format!("{OTHER256}  other.bin\n"))]);
    let (c, _) = checker(&site);
    assert_eq!(run(&c, SHA256, None, false).await, SumsOutcome::Nothing);
    // Names must match exactly, not by suffix: another directory's file is not this one.
    let site = Site::with(&[(
        "/pub/SHA256SUMS",
        &format!("{OTHER256}  old/tool-1.0.tar.gz\n"),
    )]);
    let (c, _) = checker(&site);
    assert_eq!(run(&c, SHA256, None, false).await, SumsOutcome::Nothing);
}

#[tokio::test]
async fn a_bare_hash_in_a_shared_file_is_not_a_checksum() {
    let site = Site::with(&[("/pub/SHA256SUMS", &format!("{OTHER256}\n"))]);
    let (c, _) = checker(&site);
    assert_eq!(run(&c, SHA256, None, false).await, SumsOutcome::Nothing);
}

#[tokio::test]
async fn a_listed_file_with_another_digest_is_a_mismatch_in_words() {
    let site = Site::with(&[(
        "/pub/tool-1.0.tar.gz.sha256",
        &format!("{OTHER256}  tool-1.0.tar.gz\n"),
    )]);
    let (c, _) = checker(&site);
    match run(&c, SHA256, None, false).await {
        SumsOutcome::Mismatch(d) => {
            assert!(d.contains("SHA-256 in tool-1.0.tar.gz.sha256"), "{d}");
            assert!(
                d.contains("111111111111…") && d.contains("9f2c41d3a5b6…"),
                "{d}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn sha512_is_computed_only_when_a_file_lists_one() {
    let site = Site::with(&[(
        "/pub/tool-1.0.tar.gz.sha512",
        &format!("{SHA512}  tool-1.0.tar.gz\n"),
    )]);
    let (c, _) = checker(&site);
    let ok = Sha512(Ok(SHA512.into()));
    assert_eq!(
        run(&c, SHA256, Some(&ok), false).await,
        matched("sha512", "tool-1.0.tar.gz.sha512")
    );
    let bad = Sha512(Ok("00".repeat(64)));
    match run(&c, SHA256, Some(&bad), false).await {
        SumsOutcome::Mismatch(d) => assert!(d.contains("SHA-512"), "{d}"),
        other => panic!("{other:?}"),
    }
    // The file cannot be read (moved, changed): neutral, not a mismatch.
    let gone = Sha512(Err("the file changed on disk".into()));
    assert_eq!(
        run(&c, SHA256, Some(&gone), false).await,
        SumsOutcome::Failed("the file changed on disk".into())
    );
    // A SHA-256 file never asks for the SHA-512.
    let site = Site::with(&[("/pub/tool-1.0.tar.gz.sha256", &format!("{SHA256}\n"))]);
    let (c, _) = checker(&site);
    let panics = Sha512(Err("must not be asked".into()));
    assert_eq!(
        run(&c, SHA256, Some(&panics), false).await,
        matched("sha256", "tool-1.0.tar.gz.sha256")
    );
}

#[tokio::test]
async fn html_and_junk_are_not_checksum_files() {
    for body in [
        "<!doctype html><html><body>404 not found</body></html>",
        "",
        "hello\nworld\n",
        "short  tool-1.0.tar.gz\n",
    ] {
        let site = Site::with(&[("/pub/tool-1.0.tar.gz.sha256", body)]);
        let (c, _) = checker(&site);
        assert_eq!(
            run(&c, SHA256, None, false).await,
            SumsOutcome::Nothing,
            "{body:?}"
        );
    }
}

#[tokio::test]
async fn at_most_four_requests_and_404s_are_remembered_for_a_day() {
    let site = Site::with(&[(
        "/pub/sha256sums.txt",
        &format!("{SHA256}  tool-1.0.tar.gz\n"),
    )]);
    let (c, now) = checker(&site);
    // First check: the four sidecars/shared names, all missing.
    assert_eq!(run(&c, SHA256, None, false).await, SumsOutcome::Nothing);
    assert_eq!(
        site.paths(),
        [
            "/pub/tool-1.0.tar.gz.sha256",
            "/pub/tool-1.0.tar.gz.sha256sum",
            "/pub/tool-1.0.tar.gz.sha512",
            "/pub/SHA256SUMS"
        ]
    );
    // Second check: those four are remembered, so the remaining two are asked, and the
    // last one exists.
    assert_eq!(
        run(&c, SHA256, None, false).await,
        matched("sha256", "sha256sums.txt")
    );
    assert_eq!(site.paths().len(), 6);
    assert_eq!(
        &site.paths()[4..],
        ["/pub/SHA512SUMS", "/pub/sha256sums.txt"]
    );
    // Everything but the found file is remembered: a third check asks nothing missing.
    let before = site.paths().len();
    run(&c, SHA256, None, false).await;
    assert_eq!(site.paths().len(), before + 1, "only the file that exists");
    // After a day they are asked again.
    now.store(NOW + 24 * 3600, Ordering::SeqCst);
    run(&c, SHA256, None, false).await;
    assert_eq!(site.paths().len(), before + 1 + 4);
    // A person asking again ignores the memory: the names not remembered as missing go
    // first, then the remembered ones with the requests left (at most four in all).
    let before = site.paths().len();
    assert_eq!(
        run(&c, SHA256, None, true).await,
        matched("sha256", "sha256sums.txt")
    );
    assert_eq!(
        &site.paths()[before..],
        ["/pub/SHA512SUMS", "/pub/sha256sums.txt"]
    );
}

#[tokio::test]
async fn a_soft_404_page_does_not_hide_the_real_checksum_file() {
    // A host that answers 200 with an HTML page for any unknown name.
    let site = Site::with(&[
        (
            "/pub/tool-1.0.tar.gz.sha256",
            "<html><body>Not found</body></html>",
        ),
        ("/pub/SHA256SUMS", &format!("{SHA256}  tool-1.0.tar.gz\n")),
    ]);
    let (c, _) = checker(&site);
    assert_eq!(
        run(&c, SHA256, None, false).await,
        matched("sha256", "SHA256SUMS")
    );
    assert_eq!(site.paths().len(), 4);
    // The page is remembered like a 404: the next check does not ask for it again.
    let before = site.paths().len();
    run(&c, SHA256, None, false).await;
    assert_eq!(site.paths().len(), before + 1, "only the real file");
}

#[tokio::test]
async fn hashing_the_file_is_not_counted_against_the_request_deadline() {
    struct Slow;
    #[async_trait]
    impl Sha512Source for Slow {
        async fn sha512(&self) -> Result<String, String> {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            Ok(SHA512.into())
        }
    }
    let site = Site::with(&[(
        "/pub/tool-1.0.tar.gz.sha512",
        &format!("{SHA512}  tool-1.0.tar.gz\n"),
    )]);
    let now = Arc::new(AtomicI64::new(NOW));
    let c = SumsChecker::new(site.clone(), Arc::new(move || now.load(Ordering::SeqCst)))
        .with_deadline(std::time::Duration::from_millis(100));
    assert_eq!(
        run(&c, SHA256, Some(&Slow), false).await,
        matched("sha512", "tool-1.0.tar.gz.sha512")
    );
}

#[tokio::test]
async fn the_first_file_that_exists_decides() {
    // A sidecar that does not list the name stops the search, even though SHA256SUMS would.
    let site = Site::with(&[
        (
            "/pub/tool-1.0.tar.gz.sha256",
            &format!("{OTHER256}  something-else\n"),
        ),
        ("/pub/SHA256SUMS", &format!("{SHA256}  tool-1.0.tar.gz\n")),
    ]);
    let (c, _) = checker(&site);
    assert_eq!(run(&c, SHA256, None, false).await, SumsOutcome::Nothing);
    assert_eq!(site.paths().len(), 1);
}

#[tokio::test]
async fn size_and_network_trouble_never_become_a_result() {
    // Too large: skipped like a missing file, the search goes on.
    let site = Site::with(&[("/pub/SHA256SUMS", &format!("{SHA256}  tool-1.0.tar.gz\n"))]);
    site.put("/pub/tool-1.0.tar.gz.sha256", Err(FetchError::TooLarge));
    site.put(
        "/pub/tool-1.0.tar.gz.sha256sum",
        Err(FetchError::Status(500)),
    );
    let (c, _) = checker(&site);
    assert_eq!(
        run(&c, SHA256, None, false).await,
        matched("sha256", "SHA256SUMS")
    );
    // A host that does not answer ends the search; said only when a person asked.
    let site = Site::default();
    site.put(
        "/pub/tool-1.0.tar.gz.sha256",
        Err(FetchError::Network("the request timed out".into())),
    );
    let site = Arc::new(site);
    let (c, _) = checker(&site);
    assert_eq!(run(&c, SHA256, None, false).await, SumsOutcome::Nothing);
    assert_eq!(site.paths().len(), 1, "no more requests to a silent host");
    assert!(
        matches!(run(&c, SHA256, None, true).await, SumsOutcome::Failed(r) if r.contains("timed out"))
    );
}

#[tokio::test]
async fn only_the_site_without_user_info_or_query_is_asked() {
    // The Site fetcher asserts the URL has no user info and no query.
    let site = Site::with(&[("/dir/a%20b.bin.sha256", format!("{SHA256}  a b.bin\n"))]);
    let (c, _) = checker(&site);
    let u =
        Url::parse("https://user:secret@example.org:8443/dir/a%20b.bin?token=1#frag").expect("url");
    let d = Download {
        requested_url: &u,
        final_url: None,
        size: 1,
        sha256: SHA256,
        blake3: B3,
        sha512: None,
    };
    assert!(
        matches!(c.check(&d, false).await, SumsOutcome::Match { source_url, .. }
        if source_url == "https://example.org:8443/dir/a%20b.bin.sha256")
    );
}

// ---- the two checks folded into one --------------------------------------------

#[test]
fn one_result_from_two_checks() {
    let signed = || SiteOutcome::Signed {
        key_id: "k1-x".into(),
        first_seen: 5,
    };
    let sum = || matched("sha256", "f");
    let d = |site, sums| combine("example.org".into(), site, sums);
    assert_eq!(d(signed(), sum()).tag(), "site_signed");
    assert_eq!(d(SiteOutcome::Nothing, sum()).tag(), "checksum_match");
    assert_eq!(d(SiteOutcome::Nothing, SumsOutcome::Nothing).tag(), "none");
    // A mismatch from either wins over a match from the other.
    let r = d(signed(), SumsOutcome::Mismatch("x".into()));
    assert!(matches!(
        r,
        PublisherCheck::Mismatch {
            source: CheckSource::ChecksumFile,
            ..
        }
    ));
    let r = d(SiteOutcome::Mismatch("x".into()), sum());
    assert!(matches!(
        r,
        PublisherCheck::Mismatch {
            source: CheckSource::SiteManifest,
            ..
        }
    ));
    // A changed key outranks a checksum match: it needs the person's answer.
    let kc = SiteOutcome::KeyChanged {
        new_key_id: "k1-n".into(),
    };
    assert_eq!(d(kc, sum()).tag(), "key_changed");
    // A failure shows only when nothing better is known.
    let failed = |pinned| SiteOutcome::Failed {
        reason: "r".into(),
        pinned,
    };
    assert_eq!(d(failed(false), sum()).tag(), "checksum_match");
    assert_eq!(d(failed(false), SumsOutcome::Nothing).tag(), "check_failed");
    // On a site NDM has a pinned key for, a broken or missing manifest is not
    // papered over by a checksum file anyone who controls the server can publish.
    assert_eq!(d(failed(true), sum()).tag(), "check_failed");
    assert_eq!(
        d(SiteOutcome::Nothing, SumsOutcome::Failed("r".into())).tag(),
        "check_failed"
    );
}

#[tokio::test]
async fn switched_off_checks_make_no_requests() {
    let site = Site::with(&[("/pub/tool-1.0.tar.gz.sha256", &format!("{SHA256}\n"))]);
    let fc = FileChecker::new(
        site.clone(),
        Arc::new(MemorySerials::default()),
        Arc::new(MemoryPins::default()),
    );
    let u = url();
    let d = Download {
        requested_url: &u,
        final_url: None,
        size: 1,
        sha256: SHA256,
        blake3: B3,
        sha512: None,
    };
    let off = CheckOptions::default();
    assert_eq!(fc.check(&d, &off).await, PublisherCheck::Nothing);
    assert!(site.paths().is_empty());
    let sums_only = CheckOptions {
        checksum_files: true,
        ..CheckOptions::default()
    };
    assert_eq!(fc.check(&d, &sums_only).await.tag(), "checksum_match");
    assert!(
        site.paths().iter().all(|p| p.starts_with("/pub/")),
        "no manifest request"
    );
    let site_only = CheckOptions {
        site_manifest: true,
        ..CheckOptions::default()
    };
    let before = site.paths().len();
    assert_eq!(fc.check(&d, &site_only).await, PublisherCheck::Nothing);
    assert_eq!(&site.paths()[before..], ["/.well-known/ndm-manifest.json"]);
}
