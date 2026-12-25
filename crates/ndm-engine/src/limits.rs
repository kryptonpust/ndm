//! Politeness and rate limiting (architecture §4.3): per-host connection caps
//! and request rate, `Retry-After` penalties shared by all connections to a
//! host, and byte-rate caps (global and per job) built on `governor`.

use std::num::NonZeroU32;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

/// Limits that apply to every connection to one host.
pub struct HostState {
    /// Connection slots.
    pub slots: Arc<Semaphore>,
    rate: DefaultDirectRateLimiter,
    blocked_until: Mutex<Option<Instant>>,
}

impl HostState {
    pub(crate) fn new(connections: usize, requests_per_sec: u32) -> Self {
        let rps = NonZeroU32::new(requests_per_sec.max(1)).unwrap_or(NonZeroU32::MIN);
        Self {
            slots: Arc::new(Semaphore::new(connections.max(1))),
            rate: RateLimiter::direct(Quota::per_second(rps)),
            blocked_until: Mutex::new(None),
        }
    }

    /// Wait for the request-rate bucket and any active `Retry-After` penalty.
    pub(crate) async fn before_request(&self) {
        loop {
            let until = self.blocked_until.lock().ok().and_then(|g| *g);
            match until {
                Some(t) if t > Instant::now() => tokio::time::sleep_until(t).await,
                _ => break,
            }
        }
        self.rate.until_ready().await;
    }

    /// The server asked us to back off: pause all new requests to this host.
    pub(crate) fn penalise(&self, d: Duration) {
        if let Ok(mut g) = self.blocked_until.lock() {
            let t = Instant::now() + d;
            if g.is_none_or(|cur| t > cur) {
                *g = Some(t);
            }
        }
    }
}

/// A bytes-per-second cap.
pub struct ByteLimiter {
    limiter: DefaultDirectRateLimiter,
    burst: u32,
}

impl ByteLimiter {
    /// Cap at `bytes_per_sec` (clamped to `1..=u32::MAX`).
    pub fn new(bytes_per_sec: u64) -> Self {
        let rate = u32::try_from(bytes_per_sec).unwrap_or(u32::MAX).max(1);
        let nz = NonZeroU32::new(rate).unwrap_or(NonZeroU32::MIN);
        Self {
            limiter: RateLimiter::direct(Quota::per_second(nz)),
            burst: rate,
        }
    }

    /// Wait until `n` bytes may be consumed.
    pub async fn take(&self, mut n: usize) {
        while n > 0 {
            let k = u32::try_from(n).unwrap_or(u32::MAX).min(self.burst);
            if let Some(nz) = NonZeroU32::new(k) {
                // Cannot fail: k <= burst by construction.
                let _ = self.limiter.until_n_ready(nz).await;
            }
            n -= k as usize;
        }
    }
}

/// A speed cap that can be changed while jobs run: a job's own cap (`ndm limit`) and
/// the global cap (the automation scheduler lowers it inside a download window).
/// Every transfer reads the current limiter on each `take`.
#[derive(Default)]
pub struct LiveLimit {
    current: Mutex<Option<Arc<ByteLimiter>>>,
}

impl LiveLimit {
    /// A cap of `bytes_per_sec`, or none.
    pub fn new(bytes_per_sec: Option<u64>) -> Self {
        Self {
            current: Mutex::new(bytes_per_sec.map(|b| Arc::new(ByteLimiter::new(b)))),
        }
    }

    /// Change the cap; takes effect for the next chunk.
    pub fn set(&self, bytes_per_sec: Option<u64>) {
        let new = bytes_per_sec.map(|b| Arc::new(ByteLimiter::new(b)));
        *self
            .current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = new;
    }

    /// The cap now, in bytes per second (`None`: unlimited).
    pub fn get(&self) -> Option<u64> {
        self.current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|l| u64::from(l.burst))
    }

    /// Wait until `n` bytes may be consumed.
    pub async fn take(&self, n: usize) {
        let limiter = self
            .current
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(l) = limiter {
            l.take(n).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_live_limit_can_be_changed_and_lifted() {
        let l = LiveLimit::new(Some(10_000));
        let start = Instant::now();
        l.take(10_000).await;
        l.take(5_000).await; // needs ~0.5 s
        assert!(start.elapsed() >= Duration::from_millis(400));
        l.set(None);
        let start = Instant::now();
        l.take(1_000_000).await;
        assert!(start.elapsed() < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn byte_limiter_spreads_traffic_over_time() {
        let l = ByteLimiter::new(10_000);
        let start = Instant::now();
        l.take(10_000).await; // burst
        l.take(3_000).await; // needs ~0.3 s more
        assert!(start.elapsed() >= Duration::from_millis(250));
    }

    #[tokio::test]
    async fn global_cap_can_change_while_in_use() {
        let cap = LiveLimit::new(None);
        let start = Instant::now();
        cap.take(1_000_000).await; // unlimited
        assert!(start.elapsed() < Duration::from_millis(100));
        cap.set(Some(10_000));
        cap.take(10_000).await; // burst
        cap.take(3_000).await; // ~0.3 s
        assert!(start.elapsed() >= Duration::from_millis(250));
        cap.set(None);
        cap.take(1_000_000).await;
    }

    #[tokio::test]
    async fn penalty_blocks_new_requests() {
        let h = HostState::new(2, 1000);
        h.penalise(Duration::from_millis(150));
        let start = Instant::now();
        h.before_request().await;
        assert!(start.elapsed() >= Duration::from_millis(140));
    }
}

/// A counter with a high-water mark (concurrency metrics).
#[derive(Default)]
pub(crate) struct Gauge {
    cur: AtomicUsize,
    peak: AtomicUsize,
}

impl Gauge {
    pub(crate) fn enter(self: &Arc<Self>) -> GaugeGuard {
        let now = self.cur.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        GaugeGuard(Arc::clone(self))
    }

    pub(crate) fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }
}

/// Decrements its [`Gauge`] on drop.
pub(crate) struct GaugeGuard(Arc<Gauge>);

impl Drop for GaugeGuard {
    fn drop(&mut self) {
        self.0.cur.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Global cap on simultaneous HTTP requests across all jobs.
///
/// Lock order: a worker takes its host slot first, then this permit, and holds
/// it only while a request is in flight (never across a backoff sleep). A
/// permit holder never waits for anything else, so the order cannot deadlock.
pub(crate) struct ConnGate {
    sem: Arc<Semaphore>,
    in_flight: Arc<Gauge>,
}

impl ConnGate {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            sem: Arc::new(Semaphore::new(limit.max(1))),
            in_flight: Arc::new(Gauge::default()),
        }
    }

    pub(crate) async fn acquire(&self) -> Option<ConnPermit> {
        let permit = Arc::clone(&self.sem).acquire_owned().await.ok()?;
        Some(ConnPermit {
            _permit: permit,
            _guard: self.in_flight.enter(),
        })
    }

    pub(crate) fn peak(&self) -> usize {
        self.in_flight.peak()
    }
}

/// One slot of the global connection cap.
pub(crate) struct ConnPermit {
    _permit: OwnedSemaphorePermit,
    _guard: GaugeGuard,
}
