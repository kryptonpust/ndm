//! The site-manifest check of a finished download: fetch the manifest from the site the
//! download came from, verify it against the key NDM has pinned for that domain (trust
//! on first use), compare. Fetching is injected; the engine supplies it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use url::Url;

use crate::matching::{Download, Match, digests_matter, match_download};
use crate::types::Pin;
use crate::verify::VerifiedManifest;
use crate::verify::{
    MAX_MANIFEST_BYTES, Trust, check_serial, looks_like_manifest, pin_after, verify_manifest,
};

/// Path of the manifest on a site.
pub const WELL_KNOWN_PATH: &str = "/.well-known/ndm-manifest.json";

/// How long "this host has no such file" is remembered.
pub const MISS_TTL_SECS: i64 = 24 * 3600;
const MISS_CAP: usize = 4096;

/// What a fetch returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// A fresh body and its `ETag`.
    Body {
        /// The bytes (at most the limit asked for).
        bytes: Vec<u8>,
        /// Validator for the next conditional request.
        etag: Option<String>,
    },
    /// `304`: the cached copy is current.
    NotModified,
}

/// Why a fetch failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    /// `404`, `410` (or `403`): the site serves no such file.
    #[error("it serves no such file")]
    NotFound,
    /// Another HTTP status.
    #[error("it answered HTTP {0}")]
    Status(u16),
    /// Connection, TLS, timeout or redirect-off-the-host trouble.
    #[error("{0}")]
    Network(String),
    /// The body is larger than the limit.
    #[error("the file is too large")]
    TooLarge,
}

/// Fetches one small public file from the host a download came from. Implemented by
/// the engine over its HTTP stack: size-limited, short timeout, no cookies, no job
/// data, never follows a redirect to another host.
#[async_trait]
pub trait Fetcher: Send + Sync {
    /// `GET url`, conditional when `etag` is known, reading at most `max_bytes`.
    async fn get(
        &self,
        url: &Url,
        etag: Option<&str>,
        max_bytes: usize,
    ) -> Result<Fetched, FetchError>;
}

/// Remembers the highest serial accepted per domain (so an old manifest cannot be put
/// back after a restart). The engine implements it over the store.
pub trait SerialStore: Send + Sync {
    /// The stored serial for `key`.
    fn get(&self, key: &str) -> Option<u64>;
    /// Store `serial` for `key` (replacing what was there).
    fn put(&self, key: &str, serial: u64);
}

/// The keys pinned per domain. The engine implements it over the store.
pub trait PinStore: Send + Sync {
    /// The pin of `domain`.
    fn get(&self, domain: &str) -> Option<Pin>;
    /// Replace the pin of `domain`.
    fn put(&self, domain: &str, pin: &Pin);
}

/// A [`SerialStore`] in memory (tests).
#[derive(Debug, Default)]
pub struct MemorySerials(Mutex<HashMap<String, u64>>);

impl SerialStore for MemorySerials {
    fn get(&self, key: &str) -> Option<u64> {
        lock(&self.0).get(key).copied()
    }
    fn put(&self, key: &str, serial: u64) {
        lock(&self.0).insert(key.to_string(), serial);
    }
}

/// A [`PinStore`] in memory (tests).
#[derive(Debug, Default)]
pub struct MemoryPins(Mutex<HashMap<String, Pin>>);

impl PinStore for MemoryPins {
    fn get(&self, domain: &str) -> Option<Pin> {
        lock(&self.0).get(domain).cloned()
    }
    fn put(&self, domain: &str, pin: &Pin) {
        lock(&self.0).insert(domain.to_string(), pin.clone());
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The key under which a domain's highest manifest serial is stored.
pub fn serial_key(domain: &str) -> String {
    format!("publisher.serial.{domain}")
}

/// The key under which a domain's pin is stored.
pub fn pin_key(domain: &str) -> String {
    format!("filecheck.pin.{domain}")
}

/// Unix seconds now.
pub fn system_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// A clock: Unix seconds.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The site of a URL as used for pins and in the words shown: `host`, or `host:port`
/// for a non-default port. `None` for a URL without a host.
pub fn domain_of(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    Some(match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

/// `scheme://host[:port]` of `url`, without user info, path or query. Nothing the
/// user's URL carries beyond the site leaves the machine in a check.
pub fn origin_of(url: &Url) -> Option<Url> {
    let mut o = Url::parse(&format!(
        "{}://{}",
        url.scheme(),
        url.host_str()?.trim_end_matches('.')
    ))
    .ok()?;
    let _ = o.set_port(url.port());
    Some(o)
}

/// "This host has no such file", remembered for [`MISS_TTL_SECS`].
pub struct MissCache {
    seen: Mutex<HashMap<String, i64>>,
    clock: Clock,
}

impl MissCache {
    /// A cache reading time from `clock`.
    pub fn new(clock: Clock) -> Self {
        Self {
            seen: Mutex::new(HashMap::new()),
            clock,
        }
    }

    /// Was `key` recorded as missing less than 24 h ago?
    pub fn recent(&self, key: &str) -> bool {
        let now = (self.clock)();
        lock(&self.seen)
            .get(key)
            .is_some_and(|t| now - t < MISS_TTL_SECS)
    }

    /// Record `key` as missing now.
    pub fn add(&self, key: &str) {
        let now = (self.clock)();
        let mut m = lock(&self.seen);
        if m.len() >= MISS_CAP {
            m.retain(|_, t| now - *t < MISS_TTL_SECS);
            if m.len() >= MISS_CAP {
                m.clear();
            }
        }
        m.insert(key.to_string(), now);
    }

    /// Forget `key` (an explicit re-check found it).
    pub fn forget(&self, key: &str) {
        lock(&self.seen).remove(key);
    }
}

/// What the manifest check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteOutcome {
    /// Listed with these digests, signed by the key pinned for the domain.
    Signed {
        /// Id of the signing key.
        key_id: String,
        /// When the domain's key was first seen (Unix seconds).
        first_seen: i64,
    },
    /// The manifest lists this file, but the file differs.
    Mismatch(String),
    /// Signed by an unpinned key with no handover.
    KeyChanged {
        /// Id of the key now in use.
        new_key_id: String,
    },
    /// Could not be completed (said only when the person asked, or the domain has a pin).
    Failed {
        /// Why, in words.
        reason: String,
        /// NDM has a pinned key for this site. A failure then outranks a checksum
        /// that matches: someone who controls the site's server can break its
        /// manifest and publish a checksum for another file.
        pinned: bool,
    },
    /// No manifest, or it does not mention the file.
    Nothing,
}

struct Cached {
    etag: Option<String>,
    bytes: Vec<u8>,
}

/// Checks downloads against the manifest of the site they came from.
pub struct SiteChecker {
    fetcher: Arc<dyn Fetcher>,
    serials: Arc<dyn SerialStore>,
    pins: Arc<dyn PinStore>,
    cache: Mutex<HashMap<String, Cached>>,
    misses: MissCache,
    clock: Clock,
}

impl SiteChecker {
    /// A checker reading time from `clock`.
    pub fn new(
        fetcher: Arc<dyn Fetcher>,
        serials: Arc<dyn SerialStore>,
        pins: Arc<dyn PinStore>,
        clock: Clock,
    ) -> Self {
        Self {
            fetcher,
            serials,
            pins,
            cache: Mutex::new(HashMap::new()),
            misses: MissCache::new(clock.clone()),
            clock,
        }
    }

    /// Check a finished download. `force` is a person asking again: the 24 h memory
    /// of "no manifest here" is bypassed and fetch trouble is reported. `trust_new_key`
    /// names the key id the person agreed to trust when the domain's key changed.
    pub async fn check(
        &self,
        d: &Download<'_>,
        force: bool,
        trust_new_key: Option<&str>,
    ) -> SiteOutcome {
        match self.manifest(d, force, trust_new_key).await {
            Ok(m) => Self::compare(d, m).await,
            Err(outcome) => outcome,
        }
    }

    /// Compare the file with an accepted manifest. This may read the whole file (when
    /// its digests are not known yet), so no network deadline belongs around it.
    pub(crate) async fn compare(d: &Download<'_>, m: Accepted) -> SiteOutcome {
        let known = if digests_matter(&m.manifest, d) {
            match d.digests().await {
                Ok(h) => h,
                Err(reason) => {
                    return SiteOutcome::Failed {
                        reason,
                        pinned: true,
                    };
                }
            }
        } else {
            (d.sha256.to_string(), d.blake3.to_string())
        };
        let d = Download {
            sha256: &known.0,
            blake3: &known.1,
            ..*d
        };
        match match_download(&m.manifest, &d) {
            Match::Verified => SiteOutcome::Signed {
                key_id: m.manifest.key.key_id,
                first_seen: m.first_seen,
            },
            Match::Mismatch(detail) => SiteOutcome::Mismatch(detail),
            Match::NotListed => SiteOutcome::Nothing,
        }
    }

    /// Fetch and verify the site's manifest, and remember its key and serial. `Err` is
    /// the final outcome when there is none to compare with.
    pub(crate) async fn manifest(
        &self,
        d: &Download<'_>,
        force: bool,
        trust_new_key: Option<&str>,
    ) -> Result<Accepted, SiteOutcome> {
        let (Some(domain), Some(origin)) = (domain_of(d.requested_url), origin_of(d.requested_url))
        else {
            return Err(SiteOutcome::Nothing);
        };
        let Ok(url) = origin.join(WELL_KNOWN_PATH) else {
            return Err(SiteOutcome::Nothing);
        };
        let now = (self.clock)();
        let pin = self.pins.get(&domain);
        let failed = |reason: String| SiteOutcome::Failed {
            reason,
            pinned: pin.is_some(),
        };
        let miss_key = format!("manifest {domain}");
        if !force && pin.is_none() && self.misses.recent(&miss_key) {
            return Err(SiteOutcome::Nothing);
        }
        let cached = {
            let c = lock(&self.cache);
            c.get(&domain).map(|c| (c.etag.clone(), c.bytes.clone()))
        };
        let fetched = self
            .fetcher
            .get(
                &url,
                cached.as_ref().and_then(|(e, _)| e.as_deref()),
                MAX_MANIFEST_BYTES,
            )
            .await;
        // Without a pin a site with no manifest is the normal case and says nothing;
        // with one (or when asked) a failure is worth saying.
        let loud = force || pin.is_some();
        let (bytes, etag, fresh) = match (fetched, cached) {
            (Ok(Fetched::Body { bytes, etag }), _) => (bytes, etag, true),
            (Ok(Fetched::NotModified), Some((etag, bytes))) => (bytes, etag, false),
            (Ok(Fetched::NotModified), None) => {
                return Err(if loud {
                    failed("it answered 304 to a request that was not conditional".into())
                } else {
                    SiteOutcome::Nothing
                });
            }
            (Err(FetchError::NotFound), _) => {
                return Err(if pin.is_some() {
                    failed(format!(
                        "{domain} signed a manifest before and no longer serves one; NDM can't tell whether that is deliberate"
                    ))
                } else {
                    self.misses.add(&miss_key);
                    SiteOutcome::Nothing
                });
            }
            (Err(e), _) => {
                return Err(if loud {
                    failed(format!("could not fetch its manifest: {e}"))
                } else {
                    SiteOutcome::Nothing
                });
            }
        };
        if !looks_like_manifest(&bytes) {
            // A page that is not a manifest (a catch-all "not found" page, say).
            return Err(if pin.is_some() {
                failed("its manifest was rejected: it is not a manifest".into())
            } else {
                self.misses.add(&miss_key);
                SiteOutcome::Nothing
            });
        }
        self.misses.forget(&miss_key);
        let m = match verify_manifest(&bytes, &domain, pin.as_ref(), now) {
            Ok(m) => m,
            Err(e) => return Err(failed(format!("its manifest was rejected: {e}"))),
        };
        let skey = serial_key(&domain);
        let seen = self.serials.get(&skey).unwrap_or(0);
        let new_pin = if m.trust == Trust::Changed {
            if trust_new_key != Some(m.key.key_id.as_str()) {
                return Err(SiteOutcome::KeyChanged {
                    new_key_id: m.key.key_id,
                });
            }
            // The person named this key: it replaces the pin, and its serials start
            // afresh (a lost key often means a restarted counter).
            self.serials.put(&skey, m.serial);
            let p = Pin {
                first_seen: now,
                keys: vec![m.key.clone()],
            };
            self.pins.put(&domain, &p);
            p
        } else {
            if let Err(e) = check_serial(m.serial, seen) {
                return Err(failed(format!("its manifest was rejected: {e}")));
            }
            if m.serial > seen {
                self.serials.put(&skey, m.serial);
            }
            let p = pin_after(pin.as_ref(), &m, now);
            if pin.as_ref() != Some(&p) {
                self.pins.put(&domain, &p);
            }
            p
        };
        if fresh {
            lock(&self.cache).insert(domain.clone(), Cached { etag, bytes });
        }
        Ok(Accepted {
            manifest: m,
            first_seen: new_pin.first_seen,
        })
    }
}

/// A manifest that passed every check, and since when the site's key is known.
pub(crate) struct Accepted {
    manifest: VerifiedManifest,
    first_seen: i64,
}
