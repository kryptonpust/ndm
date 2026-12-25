//! Help of other devices with a torrent that runs here (`docs/torrent-together.md`). The
//! torrent library downloads; this only decides whether others may help and tells the
//! [`Together`] what it needs to know. The job's choice is looked up again and again, so a
//! change takes effect while the torrent runs.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ndm_torrent::{AddRequest, Phase, Status, TorrentDriver, Wanted};
use ndm_types::torrent::TorrentInfo;
use ndm_types::{JobId, TogetherInfo};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::{Engine, Progress, plock};
use crate::together::Together;

/// How often the [`Together`] hears how the torrent stands.
const TELL: Duration = Duration::from_millis(500);
/// Most connected peers that a helper is told about.
const MAX_PEERS: usize = 50;
/// How long stopping may take.
const STOP: Duration = Duration::from_secs(5);

/// An address of this device, which means another device to a helper. `::ffff:127.0.0.1`
/// is one too.
fn is_own(peer: &SocketAddr) -> bool {
    peer.ip().to_canonical().is_loopback()
}

/// How a torrent stands that others help with.
#[derive(Debug, Clone, Default)]
pub struct TorrentNow {
    /// The files it works on and what of them is missing.
    pub wanted: Wanted,
    /// Bytes fetched from peers since it was started, the helpers among them.
    pub fetched: u64,
}

/// A running torrent that other devices may help with. It already has a piece, so that a
/// peer that connects now learns what it has.
pub struct TorrentHelpJob {
    /// The job.
    pub id: JobId,
    /// Which devices may help (ids); `None`: all.
    pub devices: Option<Vec<String>>,
    /// Info-hash, hex.
    pub info_hash: String,
    /// The `.torrent` file.
    pub metainfo: Vec<u8>,
    /// Peers the job was given and some it is connected to.
    pub peers: Vec<SocketAddr>,
    /// Where the torrent accepts connections here.
    pub listen: SocketAddr,
    /// The job's download limit.
    pub down_bps: Option<u32>,
    /// How it stands, kept up to date.
    pub now: watch::Receiver<TorrentNow>,
    /// Who helped in earlier runs.
    pub before: TogetherInfo,
    /// No more help wanted.
    pub stop: CancellationToken,
    /// Where to report who does what. Written to the database: not too often.
    pub report: Arc<dyn Fn(TogetherInfo) + Send + Sync>,
}

/// The helpers of one running torrent job.
pub(super) struct Helpers {
    engine: Engine,
    id: JobId,
    progress: watch::Sender<Progress>,
    info_hash: String,
    metainfo: Vec<u8>,
    peers: Vec<SocketAddr>,
    down_bps: Option<u32>,
    /// The choice that has been acted on; `None` before the first look.
    choice: Option<Option<ndm_types::Together>>,
    /// Once that is settled, the size of the wanted files then; `None` while it waits for
    /// the first piece. Another selection is looked at again.
    settled: Option<u64>,
    running: Option<Running>,
}

struct Running {
    now: watch::Sender<TorrentNow>,
    told: Instant,
    _stop: DropGuard,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Helpers {
    pub(super) fn new(
        engine: &Engine,
        id: JobId,
        progress: &watch::Sender<Progress>,
        info_hash: &str,
        metainfo: &[u8],
        req: &AddRequest,
    ) -> Self {
        Self {
            engine: engine.clone(),
            id,
            progress: progress.clone(),
            info_hash: info_hash.to_owned(),
            metainfo: metainfo.to_vec(),
            peers: req.peers.clone(),
            down_bps: req.limits.down_bps,
            choice: None,
            settled: None,
            running: None,
        }
    }

    /// Do what the job asks for now. `missing` is the torrent's state while something of
    /// it is still to be fetched.
    pub(super) async fn follow(
        &mut self,
        driver: &Arc<dyn TorrentDriver>,
        info: &TorrentInfo,
        missing: Option<&Status>,
        cancel: &CancellationToken,
    ) {
        let Some(st) = missing else {
            return self.stop().await;
        };
        let choice = match self.engine.inner.store.get_job(self.id) {
            Ok(job) => job.request.policy.together,
            Err(e) => return tracing::warn!(error = %e, "could not look up the helpers"),
        };
        if self.choice.as_ref() != Some(&choice) {
            self.stop().await;
            let off = choice.is_none();
            self.choice = Some(choice);
            if off {
                self.note(None);
            }
        }
        if let Some(r) = &mut self.running {
            if r.told.elapsed() >= TELL {
                match driver.wanted(&self.info_hash).await {
                    Ok(wanted) => {
                        r.now.send_replace(TorrentNow {
                            wanted,
                            fetched: st.fetched,
                        });
                    }
                    Err(e) => tracing::debug!(error = %e, "what is missing cannot be told"),
                }
                r.told = Instant::now();
            }
            return;
        }
        let Some(devices) = self
            .choice
            .iter()
            .flatten()
            .next()
            .map(|c| c.devices.clone())
        else {
            return;
        };
        if self.settled == Some(st.total) || st.phase != Phase::Downloading {
            return;
        }
        let hook = plock(&self.engine.inner.together).clone();
        let min = self.engine.inner.cfg.together_torrent_min_size;
        let why = if info.private {
            Some("the torrent is private: its tracker accounts belong to one client")
        } else if st.total.saturating_sub(st.done) < min {
            Some("little of the torrent is left to fetch")
        } else if hook.is_none() {
            Some("other devices are not available here")
        } else {
            None
        };
        let listen = driver.listen_addr();
        match (hook, why, listen) {
            // A peer that connects before the first piece never hears what arrives.
            (Some(_), None, Some(_)) if st.done == 0 => {}
            (Some(hook), None, Some(listen)) => {
                let Ok(wanted) = driver.wanted(&self.info_hash).await else {
                    return;
                };
                self.settled = Some(st.total);
                // The helpers need not look for peers of their own first.
                let mut peers = driver.peers(&self.info_hash);
                peers.retain(|p| !is_own(p) && !self.peers.contains(p));
                peers.truncate(MAX_PEERS);
                peers.extend(&self.peers);
                let now = TorrentNow {
                    wanted,
                    fetched: st.fetched,
                };
                self.start(hook, devices, listen, peers, now, cancel);
            }
            (_, why, _) => {
                self.settled = Some(st.total);
                self.note(why.or(Some("this torrent accepts no connections")));
            }
        }
    }

    fn start(
        &mut self,
        hook: Arc<dyn Together>,
        devices: Option<Vec<String>>,
        listen: SocketAddr,
        peers: Vec<SocketAddr>,
        now: TorrentNow,
        cancel: &CancellationToken,
    ) {
        let (now, seen) = watch::channel(now);
        let stop = cancel.child_token();
        let (engine, id, progress) = (self.engine.clone(), self.id, self.progress.clone());
        let job = TorrentHelpJob {
            id,
            devices,
            info_hash: self.info_hash.clone(),
            metainfo: self.metainfo.clone(),
            peers,
            listen,
            down_bps: self.down_bps,
            now: seen,
            before: self.recorded(),
            stop: stop.clone(),
            report: Arc::new(move |info| engine.write_helpers(id, info, &progress)),
        };
        let task = tokio::spawn(async move { hook.torrent(job).await });
        self.running = Some(Running {
            now,
            told: Instant::now(),
            _stop: stop.clone().drop_guard(),
            stop,
            task,
        });
    }

    /// Let the helpers go, and wait until that is on record.
    pub(super) async fn stop(&mut self) {
        self.settled = None;
        if let Some(r) = self.running.take() {
            r.stop.cancel();
            if tokio::time::timeout(STOP, r.task).await.is_err() {
                tracing::warn!("letting other devices go took too long");
            }
        }
    }

    fn recorded(&self) -> TogetherInfo {
        let job = self.engine.inner.store.get_job(self.id).ok();
        job.and_then(|j| j.resolved?.together).unwrap_or_default()
    }

    /// Why no other device helps; what they fetched before stays.
    fn note(&self, why: Option<&str>) {
        let mut info = self.recorded();
        let note = why.map(|w| format!("Only this device: {w}"));
        if info.note == note {
            return;
        }
        info.note = note;
        info.devices.iter_mut().for_each(|d| d.speed_bps = 0);
        self.engine.write_helpers(self.id, info, &self.progress);
    }
}

impl Engine {
    /// Put down who helps with a job, and tell those who watch it.
    fn write_helpers(&self, id: JobId, info: TogetherInfo, progress: &watch::Sender<Progress>) {
        let store = &self.inner.store;
        let Some(mut resolved) = store.get_job(id).ok().and_then(|j| j.resolved) else {
            return;
        };
        resolved.together = Some(info);
        match store.set_resolved(id, &resolved) {
            Ok(()) => progress.send_modify(|p| p.together += 1),
            Err(e) => tracing::warn!(error = %e, "who helped was not written down"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mapped_loopback_address_is_this_device() {
        let own = |a: &str| is_own(&a.parse().expect("address"));
        assert!(own("127.0.0.1:1"));
        assert!(own("[::1]:1"));
        assert!(own("[::ffff:127.0.0.1]:1"));
        assert!(!own("[::ffff:192.0.2.1]:1"));
    }
}
