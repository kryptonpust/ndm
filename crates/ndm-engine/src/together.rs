//! Where downloading with several devices plugs into the engine.
//!
//! The engine resolves the address, owns the `.part` file, and moves the finished file into
//! place as for any download. In between it hands the transfer to a [`Together`], if the
//! request asks for help and one is set ([`crate::Engine::set_together`]). That one can give
//! the transfer back at any time with what is there so far ([`TogetherEnd::Alone`]), and the
//! engine goes on with its own connections. So a download never depends on other devices.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use ndm_store::SegmentRecord;
use ndm_types::{ErrorClass, JobError, JobId, JobRequest, TogetherInfo, is_secret_header};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::engine::{Engine, WeakEngine};
pub use crate::engine::{TorrentHelpJob, TorrentNow};
use crate::error::FetchError;
use crate::hasher::Digests;
use crate::http::{HttpDriver, Validators, from_reqwest};
use crate::limits::LiveLimit;
use crate::ranged::RangedError;
use crate::transfer::Progress;

/// Downloads a file with the help of other devices.
#[async_trait]
pub trait Together: Send + Sync + 'static {
    /// Fetch the file into the `.part` file. Must return soon after `job.stop` is cancelled.
    async fn download(&self, job: TogetherJob) -> TogetherEnd;

    /// Let other devices help with a torrent that runs here (`docs/torrent-together.md`).
    /// The engine downloads it either way. Return soon after `job.stop` is cancelled.
    async fn torrent(&self, _job: TorrentHelpJob) {}

    /// Parts of `part` that a download done together left there with a journal, checked
    /// against it, for going on alone; the journal is removed. Blocks.
    fn reclaim(&self, part: &Path) -> Vec<Range<u64>> {
        let _ = std::fs::remove_file(journal_of(part));
        Vec::new()
    }
}

/// One download to be done together.
pub struct TogetherJob {
    /// The job.
    pub id: JobId,
    /// Which devices may help (ids); `None`: all.
    pub devices: Option<Vec<String>>,
    /// The address as the person gave it.
    pub url: Url,
    /// Size of the file.
    pub size: u64,
    /// `ETag`.
    pub etag: Option<String>,
    /// `Last-Modified`.
    pub last_modified: Option<String>,
    /// The file to write to; it exists and has its full size.
    pub part: PathBuf,
    /// Parts of it that are there without a journal beside it, written by the engine alone:
    /// in order, apart from each other, and on the disk. They are not to be fetched again.
    pub have: Vec<Range<u64>>,
    /// Compute the SHA-256 and BLAKE3.
    pub digests: bool,
    /// The source, with this device's limits and politeness.
    pub seed: JobSeed,
    /// Most connections to the source.
    pub connections: usize,
    /// Pause.
    pub stop: CancellationToken,
    /// Where to report bytes and parts.
    pub progress: watch::Sender<Progress>,
    /// Where to report who does what. Written to the database: not too often.
    pub report: Arc<dyn Fn(TogetherInfo) + Send + Sync>,
}

/// How [`Together::download`] ended.
#[derive(Debug)]
pub enum TogetherEnd {
    /// The whole file is there.
    Complete(Option<Digests>),
    /// Go on without other devices; the reason has been reported. These parts are there.
    Alone(Vec<Range<u64>>),
    /// `stop` was cancelled. A later call goes on with what is there: these parts.
    Paused(Vec<Range<u64>>),
    /// The source has another version of the file.
    Changed,
    /// What is there cannot be trusted: start over without other devices.
    Useless(String),
    /// No space.
    DiskFull(String),
    /// Give up.
    Failed(JobError),
}

/// The journal of a download done together, beside its `.part` file.
pub fn journal_of(part: &Path) -> PathBuf {
    let mut name = part.as_os_str().to_owned();
    name.push(".swarm");
    name.into()
}

/// Files smaller than this are not worth the talk.
pub const MIN_SIZE: u64 = 32 << 20;

/// Why this request is not one for several devices, if it is not.
pub(crate) fn only_here(req: &JobRequest, url: &Url, size: u64, min: u64) -> Option<&'static str> {
    let login = !req.cookies.is_empty()
        || !url.username().is_empty()
        || url.password().is_some()
        || req.headers.iter().any(|(k, _)| is_secret_header(k));
    if login {
        Some("the download needs your login, which is not sent to other devices")
    } else if size < min {
        Some("the file is small")
    } else if !req.mirrors.is_empty() {
        Some("the download has several addresses already")
    } else if req.policy.max_bytes_per_sec.is_some() {
        Some("the download has a speed limit")
    } else if req.policy.play_early {
        Some("the file is fetched from the front, to be played early")
    } else {
        None
    }
}

/// These parts as one list: in order, those that overlap or touch joined.
pub(crate) fn merged(mut parts: Vec<Range<u64>>) -> Vec<Range<u64>> {
    parts.sort_by_key(|r| r.start);
    let mut out: Vec<Range<u64>> = Vec::new();
    for r in parts {
        match out.last_mut() {
            Some(l) if r.start <= l.end => l.end = l.end.max(r.end),
            _ if r.start < r.end => out.push(r),
            _ => {}
        }
    }
    out
}

/// Segment records that say these parts, in order, are there.
pub(crate) fn records_of(have: &[Range<u64>], total: u64) -> Vec<SegmentRecord> {
    let mut out: Vec<SegmentRecord> = Vec::new();
    let mut at = 0;
    for r in have {
        let (start, end) = (r.start.max(at), r.end.min(total));
        if start >= end {
            continue;
        }
        if start > at {
            out.push(SegmentRecord {
                start: at,
                end: start,
                done: 0,
            });
        }
        out.push(SegmentRecord {
            start,
            end,
            done: end - start,
        });
        at = end;
    }
    if at < total {
        out.push(SegmentRecord {
            start: at,
            end: total,
            done: 0,
        });
    }
    out
}

/// The source of a file, as this device fetches from it: with the engine's connection and
/// speed limits, and with a new link when the one behind a redirect has expired.
#[derive(Clone)]
pub struct JobSeed {
    engine: WeakEngine,
    http: HttpDriver,
    url: Url,
    /// Where `url` led last.
    found: Arc<Mutex<Option<Url>>>,
    limit: Option<Arc<LiveLimit>>,
}

impl JobSeed {
    pub(crate) fn new(
        engine: &Engine,
        http: HttpDriver,
        url: Url,
        found: Option<Url>,
        limit: Option<Arc<LiveLimit>>,
    ) -> Self {
        Self {
            engine: engine.downgrade(),
            http,
            url,
            found: Arc::new(Mutex::new(found)),
            limit,
        }
    }

    fn found(&self) -> std::sync::MutexGuard<'_, Option<Url>> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Open `range` of the version of the file that has these validators and this size.
    pub async fn open(
        &self,
        etag: Option<&str>,
        last_modified: Option<&str>,
        size: u64,
        range: Range<u64>,
    ) -> Result<BoxStream<'static, Result<Bytes, RangedError>>, RangedError> {
        let validators = Validators {
            etag: etag.map(str::to_owned),
            last_modified: last_modified.map(str::to_owned),
        };
        let mut again = true;
        loop {
            let known = self.found().clone();
            let at = known.as_ref().unwrap_or(&self.url);
            let stopped = || RangedError::Permanent("the engine has stopped".into());
            let engine = self.engine.get().ok_or_else(stopped)?;
            let (host, global) = (engine.host(at), engine.global_limit());
            let slot = Arc::clone(&host.slots).acquire_owned();
            let slot = slot.await.map_err(|_| stopped())?;
            host.before_request().await;
            let conn = engine.connection().await;
            drop(engine);
            let r = self
                .http
                .open_range(at, &validators, size, range.start, range.end)
                .await;
            let resp = match r {
                Ok(resp) => resp,
                // A signed link that has expired: ask the address itself for a new one.
                Err(FetchError::Fatal(e))
                    if e.class == ErrorClass::NeedsInput
                        && known.as_ref().is_some_and(|k| *k != self.url)
                        && std::mem::take(&mut again) =>
                {
                    *self.found() = None;
                    continue;
                }
                Err(e) => {
                    if let Some(d) = e.retry_after() {
                        host.penalise(d);
                    }
                    return Err(e.into());
                }
            };
            *self.found() = Some(resp.url().clone());
            let limit = self.limit.clone();
            let body = resp.bytes_stream().then(move |b| {
                // The places are given back with the stream.
                let _held = (&slot, &conn);
                let (global, limit) = (Arc::clone(&global), limit.clone());
                async move {
                    let b = b.map_err(|e| RangedError::from(from_reqwest(e)))?;
                    if let Some(l) = limit {
                        l.take(b.len()).await;
                    }
                    global.take(b.len()).await;
                    Ok(b)
                }
            });
            return Ok(body.boxed());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_cover_the_file() {
        let r = |v: &[Range<u64>]| -> Vec<_> {
            records_of(v, 100)
                .iter()
                .map(|r| (r.start, r.end, r.done))
                .collect()
        };
        assert_eq!(r(&[]), [(0, 100, 0)]);
        assert_eq!(r(&[0..50, 50..100]), [(0, 50, 50), (50, 100, 50)]);
        assert_eq!(
            r(&[10..20, 15..30, 90..200]),
            [
                (0, 10, 0),
                (10, 20, 10),
                (20, 30, 10),
                (30, 90, 0),
                (90, 100, 10)
            ]
        );
    }

    #[test]
    fn parts_are_joined() {
        let got = merged(vec![30..40, 0..10, 10..20, 35..50, 60..60]);
        assert_eq!(got, [0..20, 30..50]);
    }

    #[test]
    fn what_is_not_for_several_devices() {
        let url: Url = "https://example.org/f".parse().expect("url");
        let req = JobRequest::http_to_dir(url.as_str(), "/d").expect("request");
        let why = |r: &JobRequest, u: &Url| only_here(r, u, 100, 10);
        assert_eq!(why(&req, &url), None);
        assert!(only_here(&req, &url, 9, 10).is_some());
        let mut r = req.clone();
        r.cookies.push("a=b");
        assert!(why(&r, &url).is_some_and(|w| w.contains("login")));
        let mut r = req.clone();
        r.headers.push(("x-api-key".into(), "1".into()));
        assert!(only_here(&r, &url, MIN_SIZE, MIN_SIZE).is_some_and(|w| w.contains("login")));
        r.headers = vec![("PRIVATE-TOKEN".into(), "1".into())];
        assert!(why(&r, &url).is_some_and(|w| w.contains("login")));
        let with: Url = "https://me:pw@example.org/f".parse().expect("url");
        assert!(why(&req, &with).is_some_and(|w| w.contains("login")));
        let mut r = req.clone();
        r.headers.push(("Referer".into(), "https://x/".into()));
        assert_eq!(why(&r, &url), None);
    }
}
