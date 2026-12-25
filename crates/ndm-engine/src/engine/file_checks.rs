//! File checks of finished HTTPS downloads (see `docs/file-checks.md`): a manifest the
//! site signed (trust on first use) and a checksum file beside the download.
//!
//! Information only: the result goes on the receipt; nothing is blocked, moved or
//! deleted because of it, and a failing check never fails a job. Every request goes to
//! the host the download was asked from, is small (1 MiB, 10 s), carries no cookies
//! and nothing of the job beyond that host, and is never followed to another host.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ndm_publisher::{
    CheckOptions, Download, FetchError, Fetched, Fetcher, FileChecker, Pin, PinStore, SerialStore,
    Sha512Source, pin_key,
};
use ndm_store::Store;
use ndm_types::{JobId, PublisherCheck, Receipt};
use reqwest::{Client, StatusCode, header, redirect};
use sha2::{Digest as _, Sha256, Sha512};
use url::Url;

use super::Engine;
use crate::config::EngineConfig;
use crate::error::EngineError;
use crate::hasher::{Digests, DualHasher};

/// One request, start to finish.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// The engine's file-check state: the checker and the two live switches.
pub(super) struct FileChecks {
    checker: FileChecker,
    /// `(site_manifest, checksum_files)`.
    switches: Mutex<(bool, bool)>,
    allow_insecure_http: bool,
}

impl FileChecks {
    pub(super) fn new(cfg: &EngineConfig, store: &Store) -> Result<Self, reqwest::Error> {
        let client = check_client(cfg)?;
        Ok(Self {
            checker: FileChecker::new(
                Arc::new(HttpFetcher { client }),
                Arc::new(StoreSerials(store.clone())),
                Arc::new(StorePins(store.clone())),
            ),
            switches: Mutex::new((
                cfg.file_checks.site_manifest,
                cfg.file_checks.checksum_files,
            )),
            allow_insecure_http: cfg.file_checks.allow_insecure_http,
        })
    }

    fn switches(&self) -> (bool, bool) {
        *self
            .switches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A client for the checks: no cookies, no connection to anything but the host the
/// request started at (a redirect to another host, port or scheme is not followed).
fn check_client(cfg: &EngineConfig) -> Result<Client, reqwest::Error> {
    let policy = redirect::Policy::custom(|attempt| {
        let same_site = attempt.previous().first().is_some_and(|first| {
            first.scheme() == attempt.url().scheme()
                && first.host_str() == attempt.url().host_str()
                && first.port_or_known_default() == attempt.url().port_or_known_default()
        });
        if same_site && attempt.previous().len() < 5 {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    let mut b = Client::builder()
        .redirect(policy)
        .connect_timeout(cfg.connect_timeout)
        .user_agent(cfg.user_agent.clone());
    if cfg.no_proxy {
        b = b.no_proxy();
    }
    b.build()
}

/// Fetches the small public files of a check.
struct HttpFetcher {
    client: Client,
}

#[async_trait]
impl Fetcher for HttpFetcher {
    async fn get(
        &self,
        url: &Url,
        etag: Option<&str>,
        max_bytes: usize,
    ) -> Result<Fetched, FetchError> {
        let mut req = self.client.get(url.clone()).timeout(FETCH_TIMEOUT);
        if let Some(e) = etag {
            req = req.header(header::IF_NONE_MATCH, e);
        }
        let mut resp = req
            .send()
            .await
            .map_err(|e| FetchError::Network(describe(e)))?;
        match resp.status() {
            StatusCode::NOT_MODIFIED if etag.is_some() => return Ok(Fetched::NotModified),
            // A 403 is how many file servers say "no such file".
            StatusCode::NOT_FOUND | StatusCode::GONE | StatusCode::FORBIDDEN => {
                return Err(FetchError::NotFound);
            }
            s if s.is_redirection() => {
                return Err(FetchError::Network(
                    "it redirected to another host, which NDM does not follow".into(),
                ));
            }
            s if !s.is_success() => return Err(FetchError::Status(s.as_u16())),
            _ => {}
        }
        if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
            return Err(FetchError::TooLarge);
        }
        let etag = resp
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let mut bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| FetchError::Network(describe(e)))?
        {
            if bytes.len() + chunk.len() > max_bytes {
                return Err(FetchError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Fetched::Body { bytes, etag })
    }
}

fn describe(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "the request timed out".into()
    } else if e.is_connect() {
        "could not connect".into()
    } else {
        // Without the URL: keep the text short.
        e.without_url().to_string()
    }
}

/// Highest accepted serials, kept in the store's settings table.
struct StoreSerials(Store);

impl SerialStore for StoreSerials {
    fn get(&self, key: &str) -> Option<u64> {
        self.0.get_setting(key).ok().flatten()?.parse().ok()
    }
    fn put(&self, key: &str, serial: u64) {
        if let Err(e) = self.0.set_setting(key, &serial.to_string()) {
            tracing::warn!(error = %e, "could not remember the manifest serial");
        }
    }
}

/// The key pinned per site, kept in the store's settings table.
struct StorePins(Store);

impl PinStore for StorePins {
    fn get(&self, domain: &str) -> Option<Pin> {
        let json = self.0.get_setting(&pin_key(domain)).ok().flatten()?;
        serde_json::from_str(&json).ok()
    }
    fn put(&self, domain: &str, pin: &Pin) {
        let Ok(json) = serde_json::to_string(pin) else {
            return;
        };
        if let Err(e) = self.0.set_setting(&pin_key(domain), &json) {
            tracing::warn!(error = %e, "could not remember the site's key");
        }
    }
}

/// Digests of the finished file, read from disk only when the site publishes something
/// to compare them with. The SHA-512 pass hashes SHA-256 too: if that no longer equals
/// the receipt, the file is not the one that was downloaded and the answer is "couldn't
/// check", not a mismatch. (A receipt without checksums can only vouch for the size.)
struct FileSha512 {
    path: std::path::PathBuf,
    size: u64,
    sha256: String,
    /// SHA-256 and BLAKE3, computed once for both checks.
    computed: tokio::sync::OnceCell<Digests>,
}

/// Read the whole file, which must still have the size it was downloaded with.
fn read_all(path: &std::path::Path, size: u64, mut f: impl FnMut(&[u8])) -> Result<(), String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)
        .map_err(|_| "the file is no longer where NDM saved it".to_string())?;
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("could not read the file: {e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        f(&buf[..n]);
    }
    if total == size {
        Ok(())
    } else {
        Err("the file has changed on disk since it was downloaded".to_string())
    }
}

#[async_trait]
impl Sha512Source for FileSha512 {
    async fn sha512(&self) -> Result<String, String> {
        let (path, size, want) = (self.path.clone(), self.size, self.sha256.clone());
        tokio::task::spawn_blocking(move || {
            let (mut a, mut b) = (Sha256::new(), Sha512::new());
            read_all(&path, size, |bytes| {
                a.update(bytes);
                b.update(bytes);
            })?;
            if !want.is_empty() && hex::encode(a.finalize()) != want {
                return Err("the file has changed on disk since it was downloaded".to_string());
            }
            Ok(hex::encode(b.finalize()))
        })
        .await
        .map_err(|_| "the check was interrupted".to_string())?
    }

    async fn sha256_and_blake3(&self) -> Result<(String, String), String> {
        let d = self
            .computed
            .get_or_try_init(|| async {
                let (path, size) = (self.path.clone(), self.size);
                tokio::task::spawn_blocking(move || {
                    let mut h = DualHasher::new();
                    read_all(&path, size, |bytes| h.update(bytes))?;
                    Ok::<_, String>(h.finish())
                })
                .await
                .map_err(|_| "the check was interrupted".to_string())?
            })
            .await?;
        Ok((d.sha256.clone(), d.blake3.clone()))
    }
}

impl Engine {
    /// Change which file checks run (the daemon's `checks.*` settings); applies to
    /// downloads that finish from now on and to re-checks.
    pub fn set_file_checks(&self, site_manifest: bool, checksum_files: bool) {
        *self
            .inner
            .file_checks
            .switches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (site_manifest, checksum_files);
    }

    /// True when at least one file check is switched on.
    pub fn file_checks_enabled(&self) -> bool {
        let (a, b) = self.inner.file_checks.switches();
        a || b
    }

    /// Check a finished download against what its site publishes. `None` when there is
    /// nothing to check or to check with: a torrent, a download that is not from an
    /// `https` site, or both checks switched off. `force` is a person asking: the 24 h
    /// memory of missing files is bypassed and fetch trouble is reported.
    /// `trust_new_key` names the key the person agreed to trust after a key change.
    /// Also returns the digests, if the check had to compute them.
    async fn check_file(
        &self,
        receipt: &Receipt,
        force: bool,
        trust_new_key: Option<&str>,
    ) -> Option<(PublisherCheck, Option<Digests>)> {
        let fc = &self.inner.file_checks;
        let (site_manifest, checksum_files) = fc.switches();
        if receipt.torrent.is_some() || !(site_manifest || checksum_files) {
            return None;
        }
        // A video put together here: no site lists a checksum for such a file.
        let job = self.inner.store.get_job(receipt.job_id);
        if job.is_ok_and(|j| j.request.source.is_hls()) {
            return None;
        }
        let requested = Url::parse(&receipt.source_url).ok()?;
        let ok_scheme = requested.scheme() == "https"
            || (fc.allow_insecure_http && requested.scheme() == "http");
        if !ok_scheme || requested.host_str().is_none() {
            return None;
        }
        let final_url = Url::parse(&receipt.final_url).ok();
        let sha512 = FileSha512 {
            path: receipt.path.clone(),
            size: receipt.size,
            sha256: receipt.sha256.clone(),
            computed: tokio::sync::OnceCell::new(),
        };
        let download = Download {
            requested_url: &requested,
            final_url: final_url.as_ref(),
            size: receipt.size,
            sha256: &receipt.sha256,
            blake3: &receipt.blake3,
            sha512: Some(&sha512),
        };
        let options = CheckOptions {
            site_manifest,
            checksum_files,
            force,
            trust_new_key: trust_new_key.map(str::to_string),
        };
        let check = fc.checker.check(&download, &options).await;
        Some((check, sha512.computed.into_inner()))
    }

    /// Run the checks for a just-finished job and store the result on the receipt.
    pub(super) async fn attach_file_check(&self, mut receipt: Receipt) -> Receipt {
        if receipt.publisher.is_some() {
            return receipt;
        }
        let Some(checked) = self.check_file(&receipt, false, None).await else {
            return receipt;
        };
        record(&mut receipt, checked);
        if let Err(e) = self.inner.store.update_receipt(&receipt) {
            tracing::warn!(error = %e, job = %receipt.job_id, "could not store the file check");
            receipt.publisher = None;
        }
        receipt
    }

    /// Re-run the file checks of a finished job (`ndm verify`, "Check again") and store
    /// the new result. `Ok(None)` when checking is not available for this job (see
    /// [`Engine::check_file`]).
    pub async fn recheck_file(
        &self,
        id: JobId,
        trust_new_key: Option<&str>,
    ) -> Result<Option<Receipt>, EngineError> {
        let Some(mut receipt) = self.inner.store.get_receipt(id)? else {
            return Err(EngineError::NotRunnable(id, "unfinished"));
        };
        let Some(check) = self.check_file(&receipt, true, trust_new_key).await else {
            return Ok(None);
        };
        record(&mut receipt, check);
        self.inner.store.update_receipt(&receipt)?;
        Ok(Some(receipt))
    }
}

/// Put a check's result on the receipt, with digests it worked out on the way.
fn record(receipt: &mut Receipt, (check, digests): (PublisherCheck, Option<Digests>)) {
    receipt.publisher = Some(check);
    if let Some(d) = digests {
        receipt.sha256 = d.sha256;
        receipt.blake3 = d.blake3;
    }
}
