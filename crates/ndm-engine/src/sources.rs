//! Where the bytes of one ranged transfer come from: the job's own address and,
//! once each has proved to hold the same file, its mirrors.
//!
//! A mirror never gets the job's cookies or headers: they were given for the
//! original site. A mirror that misbehaves is dropped; it cannot fail the job.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::StreamExt;
use url::Url;

use crate::error::FetchError;
use crate::http::{HttpDriver, Validators, from_reqwest};
use crate::limits::HostState;
use crate::transfer::JobCtx;

/// Most mirrors one job uses; more are ignored.
pub(crate) const MAX_MIRRORS: usize = 8;
/// Consecutive transient failures after which a mirror is dropped.
const MIRROR_FAILURES: u32 = 3;
/// Bytes compared at the start, middle and end of the file.
const SAMPLE: u64 = 64 * 1024;

/// A mirror that has not been checked yet.
pub(crate) struct Mirror {
    pub http: HttpDriver,
    pub url: Url,
    pub host: Arc<HostState>,
}

/// One address that serves the file.
pub(crate) struct Source {
    pub http: HttpDriver,
    pub url: Url,
    pub validators: Validators,
    pub host: Arc<HostState>,
    max_failures: u32,
    active: AtomicUsize,
    failures: AtomicU32,
    dead: AtomicBool,
    speed: Mutex<Option<f64>>,
}

impl Source {
    pub(crate) fn new(
        http: HttpDriver,
        url: Url,
        validators: Validators,
        host: Arc<HostState>,
        max_failures: u32,
    ) -> Self {
        Self {
            http,
            url,
            validators,
            host,
            max_failures,
            active: AtomicUsize::new(0),
            failures: AtomicU32::new(0),
            dead: AtomicBool::new(false),
            speed: Mutex::new(None),
        }
    }

    pub(crate) fn note_progress(&self) {
        self.failures.store(0, Ordering::Relaxed);
    }

    /// Remember how fast one of its connections was.
    pub(crate) fn note_speed(&self, speed: f64) {
        let mut g = self.speed.lock().unwrap_or_else(PoisonError::into_inner);
        *g = Some(g.map_or(speed, |old| (old + speed) / 2.0));
    }

    fn speed(&self) -> Option<f64> {
        *self.speed.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Counts a connection for as long as it lives.
pub(crate) struct InUse(Arc<Source>);

impl InUse {
    pub(crate) fn source(&self) -> &Arc<Source> {
        &self.0
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The addresses in use; the first is the job's own.
pub(crate) struct Sources(Mutex<Vec<Arc<Source>>>);

impl Sources {
    pub(crate) fn new(primary: Source) -> Self {
        Self(Mutex::new(vec![Arc::new(primary)]))
    }

    fn add(&self, s: Source) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::new(s));
    }

    /// The address for a new connection: the one with the fewest connections,
    /// leaving out those measured at under a quarter of the best one's speed.
    pub(crate) fn pick(&self) -> Option<InUse> {
        let g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let alive = || g.iter().filter(|s| !s.dead.load(Ordering::Relaxed));
        let best = alive().filter_map(|s| s.speed()).fold(0.0, f64::max);
        let s = alive()
            .filter(|s| s.speed().is_none_or(|v| v * 4.0 >= best))
            .min_by_key(|s| s.active.load(Ordering::Relaxed))?;
        s.active.fetch_add(1, Ordering::Relaxed);
        Some(InUse(Arc::clone(s)))
    }

    /// A request to `s` failed with `e`. True if the transfer carries on without
    /// `s` (or `s` may still recover); false if the error is the job's.
    pub(crate) fn absorb(&self, s: &Arc<Source>, e: &FetchError) -> bool {
        let g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if g.len() == 1 {
            return false;
        }
        let is_primary = Arc::ptr_eq(&g[0], s);
        let drop_it = match e {
            FetchError::Transient { .. } => {
                s.failures.fetch_add(1, Ordering::Relaxed) + 1 >= s.max_failures
            }
            FetchError::Fatal(j) if j.class == ndm_types::ErrorClass::Local => return false,
            FetchError::Fatal(_) => true,
            // The job's own address says the file changed: start again. A mirror that
            // says so is simply no longer a mirror.
            FetchError::Restart(_) if is_primary => return false,
            FetchError::Restart(_) => true,
            FetchError::Cancelled | FetchError::DiskFull(_) => return false,
        };
        if !drop_it {
            return true;
        }
        let others = g
            .iter()
            .any(|o| !Arc::ptr_eq(o, s) && !o.dead.load(Ordering::Relaxed));
        if others && !s.dead.swap(true, Ordering::Relaxed) {
            tracing::warn!(host = s.url.host_str(), error = %e.message(), "address dropped");
        }
        others
    }
}

/// Check every mirror and add the good ones to `sources`.
pub(crate) async fn join_mirrors(ctx: Arc<JobCtx>, sources: Arc<Sources>, total: u64) {
    let primary = match sources.pick() {
        Some(p) => Arc::clone(p.source()),
        None => return,
    };
    let Ok(want) = ctx
        .retry
        .with_own_budget()
        .run(|| samples(&ctx, &primary, total))
        .await
    else {
        tracing::warn!("mirrors not used: could not read samples from the job's own address");
        return;
    };
    let checks = ctx.mirrors.iter().map(|m| {
        let (ctx, sources, want) = (&ctx, &sources, &want);
        async move {
            match check(ctx, m, total, want).await {
                Ok(s) => {
                    tracing::info!(host = m.url.host_str(), "mirror joined");
                    sources.add(s);
                }
                Err(e) => {
                    tracing::warn!(host = m.url.host_str(), error = %e.message(), "mirror not used");
                }
            }
        }
    });
    futures::future::join_all(checks).await;
}

async fn check(
    ctx: &JobCtx,
    m: &Mirror,
    total: u64,
    want: &[Vec<u8>],
) -> Result<Source, FetchError> {
    let probe = {
        let _conn = ctx.gate.acquire().await.ok_or(FetchError::Cancelled)?;
        m.http.resolve(&m.url).await?
    };
    if probe.size != Some(total) {
        return Err(FetchError::transient(format!(
            "size {:?} instead of {total}",
            probe.size
        )));
    }
    if !probe.accepts_ranges {
        return Err(FetchError::transient("no range support"));
    }
    let s = Source::new(
        m.http.clone(),
        probe.final_url,
        probe.validators,
        Arc::clone(&m.host),
        MIRROR_FAILURES,
    );
    if samples(ctx, &s, total).await? != want {
        return Err(FetchError::transient("different content"));
    }
    Ok(s)
}

/// The start, middle and end of the file as `s` serves it.
async fn samples(ctx: &JobCtx, s: &Source, total: u64) -> Result<Vec<Vec<u8>>, FetchError> {
    let len = SAMPLE.min(total);
    let mut out = Vec::new();
    for pos in [0, (total - len) / 2, total - len] {
        let _slot = s
            .host
            .slots
            .acquire()
            .await
            .map_err(|_| FetchError::Cancelled)?;
        s.host.before_request().await;
        let _conn = ctx.gate.acquire().await.ok_or(FetchError::Cancelled)?;
        let resp = s
            .http
            .open_range(&s.url, &s.validators, total, pos, pos + len)
            .await?;
        // Never trust the server to stop at the end of the range.
        let mut body = resp.bytes_stream();
        let mut got = Vec::new();
        while let Some(chunk) = body.next().await {
            got.extend_from_slice(&chunk.map_err(from_reqwest)?);
            if got.len() as u64 >= len {
                break;
            }
        }
        if (got.len() as u64) < len {
            return Err(FetchError::transient("sample ended early"));
        }
        got.truncate(usize::try_from(len).unwrap_or(usize::MAX));
        out.push(got);
    }
    Ok(out)
}
