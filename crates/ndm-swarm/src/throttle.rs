//! A shared speed limit on tokio's clock.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// Lets bytes through at a fixed rate, one caller after the other. Clones share it.
#[derive(Debug, Clone)]
pub struct Throttle {
    rate: f64,
    free: Arc<Mutex<Option<Instant>>>,
}

impl Throttle {
    /// `bytes_per_sec`; 0 means no limit.
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            rate: bytes_per_sec as f64,
            free: Arc::default(),
        }
    }

    /// No limit.
    pub fn unlimited() -> Self {
        Self::new(0)
    }

    /// Wait until `n` more bytes have had their time.
    pub async fn take(&self, n: usize) {
        if self.rate <= 0.0 || n == 0 {
            return;
        }
        let until = {
            let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let until =
                free.map_or(now, |f| f.max(now)) + Duration::from_secs_f64(n as f64 / self.rate);
            *free = Some(until);
            until
        };
        tokio::time::sleep_until(until).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn callers_share_the_rate() {
        let t = Throttle::new(1000);
        let start = Instant::now();
        let (a, b) = (t.clone(), t);
        tokio::join!(a.take(500), b.take(1000));
        let took = start.elapsed().as_millis();
        assert!((1500..1510).contains(&took), "{took}");
    }
}
