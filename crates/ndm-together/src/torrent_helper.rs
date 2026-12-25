//! Another device asks for help with a torrent. This one runs it in a torrent session of its
//! own, in the temporary folder, and connects to the asking one as a peer. Everything is
//! removed when it is over.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt as _;
use ndm_mesh::{Channel, ChannelHandler, ChannelReceiver, ChannelSender, DeviceId, Mesh};
use ndm_torrent::{
    AddRequest, Limits, TorrentConfig, TorrentDriver as _, TorrentSession, TorrentSource,
};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::adapter::may_share;
use crate::helper::refusal;
use crate::lines::Here;
use crate::torrent::{Ask, Hello, MAX_HOLES, PEER, Say, line_id, recv, without};
use crate::wire::{self, Answer, No};
use crate::{Inner, lock, tunnel};

/// The folder for torrents inside the temporary one.
const FOLDER: &str = "torrents";
/// How long the asking device may take to give a part.
const GO: Duration = Duration::from_secs(60);
/// How often to look at the power supply and the settings.
const LOOK: Duration = Duration::from_secs(2);
/// How far librqbit looks ahead of a reader.
const AHEAD: u64 = 32 << 20;
/// Readers at once, one for each [`AHEAD`] of a part. When librqbit has nothing to fetch
/// before a reader, it fetches the first pieces of the files, which are likely to be at the
/// asking device already.
const READERS: usize = 8;
/// Download limit while there is nothing to do: librqbit goes on with the rest of the files.
const IDLE_BPS: u32 = 256 << 10;
/// Free space wanted beyond the files.
const SPARE_DISK: u64 = 1 << 30;

/// The torrents helped with, by who asked and info-hash.
pub type Running = Mutex<HashMap<(DeviceId, String), Arc<Job>>>;

/// One of them, as far as a later request for the same one needs to know it.
pub struct Job {
    /// Ends it.
    stop: CancellationToken,
    /// It has ended and removed what it kept.
    over: CancellationToken,
}

/// What the asking device says, read by a task of its own: `recv` must not be broken off.
struct Says {
    said: mpsc::Receiver<Say>,
    _reading: AbortOnDropHandle<()>,
}

impl Says {
    fn read(mut rx: ChannelReceiver) -> Self {
        let (to, from) = mpsc::channel(4);
        let task = tokio::spawn(async move {
            while let Ok(Some(say)) = recv::<Say>(&mut rx).await {
                if to.send(say).await.is_err() {
                    return;
                }
            }
        });
        Self {
            said: from,
            _reading: AbortOnDropHandle::new(task),
        }
    }
}

/// Remove what a run that was cut short left.
pub fn remove_leftovers(temp: &Path) {
    let dir = temp.join(FOLDER);
    if let Err(e) = std::fs::remove_dir_all(&dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(error = %e, "cannot remove old temporary torrents");
    }
}

/// Takes the questions.
pub struct Asked(pub Arc<Inner>);

#[async_trait]
impl ChannelHandler for Asked {
    async fn accept(&self, ch: Channel) {
        let peer = ch.peer();
        let task = help(Arc::clone(&self.0), ch);
        if let Err(e) = self.0.tasks.track_future(task).await {
            tracing::debug!(device = %peer, error = e, "a request for help came to nothing");
        }
    }
}

async fn no(tx: &mut ChannelSender, why: No) -> Result<(), String> {
    wire::send(tx, &Answer::No { why }).await
}

async fn help(this: Arc<Inner>, ch: Channel) -> Result<(), String> {
    let peer = ch.peer();
    let (mut tx, mut rx) = ch.split();
    let asked = async {
        let ask: Ask = recv(&mut rx).await?.ok_or("closed at once")?;
        let metainfo = rx.recv().await.map_err(|e| e.to_string())?;
        Ok::<_, String>((ask, metainfo.ok_or("no metainfo")?.to_vec()))
    };
    let (ask, metainfo) = tokio::time::timeout(this.cfg.ask_timeout, asked)
        .await
        .map_err(|_| "no message")??;
    let hash = ndm_types::torrent::info_hash_of_metainfo(&metainfo).map_err(|e| e.to_string())?;
    if hash != ask.info_hash {
        return no(&mut tx, No::NotThis).await;
    }

    let mut says = Says::read(rx);

    // One that is at it already for the same device ends first: it asks afresh.
    let key = (peer, hash.clone());
    let job = Arc::new(Job {
        stop: this.stop.child_token(),
        over: CancellationToken::new(),
    });
    // Dropped after the place among those helped with is given back.
    let _over = job.over.clone().drop_guard();
    let old = lock(&this.helping_torrents).insert(key.clone(), Arc::clone(&job));
    if let Some(old) = old {
        old.stop.cancel();
        old.over.cancelled().await;
    }

    let settings = this.mesh.settings();
    let mut why = refusal(&settings, (this.power)());
    let Some(kind) = this.cfg.torrent.clone() else {
        return no(&mut tx, No::NotThis).await;
    };
    if why.is_none() && !may_share(&this.mesh, peer) {
        why = Some(No::NotThis);
    }
    let slot = Arc::clone(&this.helping).try_acquire_owned();
    if why.is_none() && (slot.is_err() || job.stop.is_cancelled()) {
        why = Some(No::Busy);
    }
    let detail = format!("torrent {hash}");
    if let Some(why) = why {
        this.mesh
            .note(peer, "help", false, &format!("{detail}: {why:?}"));
        return no(&mut tx, why).await;
    }
    let mut dir = [0u8; 8];
    getrandom::fill(&mut dir).map_err(|e| e.to_string())?;
    let dir = this.cfg.temp.join(FOLDER).join(hex::encode(dir));
    let torrent = Torrent {
        this: &this,
        peer,
        hash,
        dir: dir.clone(),
        stop: job.stop.clone(),
    };
    let result = torrent.run(kind, &ask, metainfo, &mut tx, &mut says).await;

    {
        let mut all = lock(&this.helping_torrents);
        if all.get(&key).is_some_and(|j| Arc::ptr_eq(j, &job)) {
            all.remove(&key);
        }
    }
    let removed = tokio::task::spawn_blocking(move || {
        let removed = std::fs::remove_dir_all(&dir);
        // The last one takes the folder with it.
        if let Some(all) = dir.parent() {
            let _ = std::fs::remove_dir(all);
        }
        removed
    });
    if let Ok(Err(e)) = removed.await
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(error = %e, "cannot remove a temporary torrent");
    }
    drop(slot);
    result
}

/// One torrent helped with.
struct Torrent<'a> {
    this: &'a Arc<Inner>,
    peer: DeviceId,
    hash: String,
    dir: PathBuf,
    stop: CancellationToken,
}

impl Torrent<'_> {
    async fn run(
        &self,
        kind: TorrentConfig,
        ask: &Ask,
        metainfo: Vec<u8>,
        tx: &mut ChannelSender,
        says: &mut Says,
    ) -> Result<(), String> {
        let this = self.this;
        let mut cfg = TorrentConfig {
            state_dir: self.dir.join("state"),
            // This device's own settings for strangers.
            limits: this.engine.torrent_limits(),
            fast_resume: false,
            readers: READERS,
            ..kind
        };
        cfg.listen.set_port(0);
        let session = Arc::new(TorrentSession::new(cfg).await.map_err(|e| e.to_string())?);
        let result = self.with(&session, ask, metainfo, tx, says).await;
        let _ = session.remove(&self.hash, true).await;
        session.shutdown().await;
        result
    }

    async fn with(
        &self,
        session: &Arc<TorrentSession>,
        ask: &Ask,
        metainfo: Vec<u8>,
        tx: &mut ChannelSender,
        says: &mut Says,
    ) -> Result<(), String> {
        let (this, peer) = (self.this, self.peer);
        let mut req = AddRequest {
            source: TorrentSource::File(metainfo),
            output_dir: self.dir.join("data"),
            only_files: Some(ask.wanted.clone()),
            peers: Vec::new(),
            metadata_timeout: this.cfg.ask_timeout,
            limits: Limits {
                down_bps: ask.down_bps,
                up_bps: None,
            },
        };
        let md = session.inspect(&req).await.map_err(|e| e.to_string())?;
        let selected = md.info.selected_size();
        // The largest download this device takes from another one holds here, too.
        let max = this.mesh.settings().max_file_bytes;
        let room = fs4::available_space(&self.dir).is_ok_and(|free| free > selected + SPARE_DISK);
        let why = if md.info.private {
            // Its tracker accounts belong to one client.
            Some(No::NotThis)
        } else {
            (!room || max.is_some_and(|m| selected > m)).then_some(No::Busy)
        };
        if let Some(why) = why {
            let detail = format!("torrent {}: {why:?}", md.info.name);
            this.mesh.note(peer, "help", false, &detail);
            return no(tx, why).await;
        }
        let here = Here::look(this.mesh.settings().line, line_id(&self.hash)).await;
        wire::send(tx, &Answer::Yes { line: here.facts }).await?;

        // Nothing is fetched before the asking device says what.
        let first = tokio::select! {
            () = self.stop.cancelled() => return Ok(()),
            say = tokio::time::timeout(GO, says.said.recv()) => say,
        };
        let part = match first {
            Ok(Some(Say::Part { start, end, have })) => needed(start..end, &have)?,
            _ => return Ok(()), // not needed after all
        };
        let note = format!("torrent {}", md.info.name);
        this.mesh.note(peer, "help", true, &note);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| e.to_string())?;
        let door = listener.local_addr().map_err(|e| e.to_string())?;
        let dialler = dial(this.mesh.clone(), peer, self.hash.clone(), listener);
        let _dialler = AbortOnDropHandle::new(tokio::spawn(dialler));

        let files: Vec<(u32, u64)> = md.info.files.iter().map(|f| (f.index, f.size)).collect();
        let mut wanted = ask.wanted.clone();
        let mut work = blocks(&files, &wanted, &part);
        req.only_files = Some(files_of(&work));
        let given = this.cfg.torrent_peers.as_ref().unwrap_or(&ask.peers);
        req.peers = given
            .iter()
            .copied()
            .filter(|a| this.cfg.allow_loopback || !own(a))
            .chain([door])
            .collect();
        tokio::select! {
            () = self.stop.cancelled() => return Ok(()),
            r = session.add(&req) => r.map_err(|e| e.to_string())?,
        };

        let read = |work: Vec<Block>| {
            let task = read_all(Arc::clone(session), self.hash.clone(), work);
            AbortOnDropHandle::new(tokio::spawn(task))
        };
        let mut reader = read(std::mem::take(&mut work));
        let mut busy = true;
        let mut group = this.mesh.subscribe();
        let mut look = tokio::time::interval(LOOK);
        loop {
            tokio::select! {
                () = self.stop.cancelled() => return Ok(()),
                say = says.said.recv() => match say {
                    Some(Say::Part { start, end, have }) => {
                        let work = blocks(&files, &wanted, &needed(start..end, &have)?);
                        let only = files_of(&work);
                        if !only.is_empty() {
                            let r = session.select_files(&self.hash, &only).await;
                            r.map_err(|e| e.to_string())?;
                        }
                        session.set_limits(this.engine.torrent_limits());
                        // The old readers end with it.
                        reader = read(work);
                        busy = true;
                    }
                    // A part of them follows.
                    Some(Say::Files { wanted: new }) => wanted = new,
                    // Let go, or gone: the connection to it has broken.
                    Some(Say::Stop) | None => return Ok(()),
                },
                _ = &mut reader, if busy => {
                    busy = false;
                    session.set_limits(Limits {
                        down_bps: Some(IDLE_BPS),
                        ..this.engine.torrent_limits()
                    });
                }
                r = group.changed() => if r.is_err() {
                    return Ok(());
                },
                _ = look.tick() => {
                    if let Some(why) = refusal(&this.mesh.settings(), (this.power)()) {
                        let _ = no(tx, why).await;
                        return Ok(());
                    }
                }
            }
            // A device taken out of the group, or let only receive, drops out at once,
            // whichever of the two it is.
            if !may_share(&this.mesh, peer) {
                return Ok(());
            }
        }
    }
}

/// Take the connections of the torrent library to `listener`, one at a time, to the asking
/// device.
async fn dial(mesh: Mesh, peer: DeviceId, info_hash: String, listener: TcpListener) {
    let hello = Hello { info_hash };
    let nobody_counts = AtomicU64::new(0);
    while let Ok((tcp, _)) = listener.accept().await {
        let open = async {
            let ch = mesh
                .open_channel(peer, PEER)
                .await
                .map_err(|e| e.to_string())?;
            let (mut tx, rx) = ch.split();
            wire::send(&mut tx, &hello).await?;
            Ok::<_, String>((tx, rx))
        };
        match open.await {
            Ok((tx, rx)) => tunnel::carry(tcp, tx, rx, &nobody_counts, None).await,
            // The library tries again later.
            Err(e) => tracing::debug!(device = %peer, error = e, "no way to the asking torrent"),
        }
    }
}

/// A stretch of a file to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Block {
    file: u32,
    at: Range<u64>,
}

/// Another device cannot have meant an address of this very computer.
fn own(a: &SocketAddr) -> bool {
    let ip = a.ip().to_canonical();
    ip.is_loopback() || ip.is_unspecified()
}

/// What of `part` the asking device does not have. The work grows with the square of the
/// gaps, so there are only so many.
fn needed(part: Range<u64>, have: &[(u64, u64)]) -> Result<Vec<Range<u64>>, String> {
    if have.len() > MAX_HOLES {
        return Err("too many ranges".into());
    }
    let have: Vec<Range<u64>> = have.iter().map(|(a, b)| *a..*b).collect();
    Ok(without(std::slice::from_ref(&part), &have))
}

/// `needed` (bytes of the wanted files, put end to end) by file, in pieces of [`AHEAD`].
fn blocks(files: &[(u32, u64)], wanted: &[u32], needed: &[Range<u64>]) -> Vec<Block> {
    let mut out = Vec::new();
    let mut at = 0;
    for &(file, size) in files.iter().filter(|(i, _)| wanted.contains(i)) {
        for r in needed {
            let (mut from, to) = (r.start.max(at), r.end.min(at + size));
            while from < to {
                let end = to.min(from + AHEAD);
                out.push(Block {
                    file,
                    at: from - at..end - at,
                });
                from = end;
            }
        }
        at += size;
    }
    out
}

fn files_of(work: &[Block]) -> Vec<u32> {
    let mut files: Vec<u32> = work.iter().map(|b| b.file).collect();
    files.dedup();
    files
}

/// Read all of `work`, which makes the torrent library fetch it before the rest.
async fn read_all(session: Arc<TorrentSession>, hash: String, work: Vec<Block>) {
    let (session, hash) = (&session, &hash);
    futures::stream::iter(work)
        .for_each_concurrent(READERS, |b| read_block(session, hash, b))
        .await;
}

async fn read_block(session: &TorrentSession, hash: &str, block: Block) {
    // A torrent that was just added is still being set up.
    let mut reader = loop {
        match session.read_file(hash, block.file).await {
            Ok(r) => break r,
            Err(e) => {
                tracing::debug!(error = %e, "the torrent cannot be read yet");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };
    let start = std::io::SeekFrom::Start(block.at.start);
    if reader.seek(start).await.is_err() {
        return;
    }
    let mut left = block.at.end - block.at.start;
    let mut buf = vec![0; 1 << 18];
    while left > 0 {
        let n = usize::try_from(left).map_or(buf.len(), |l| l.min(buf.len()));
        match reader.read(&mut buf[..n]).await {
            Ok(n) if n > 0 => left = left.saturating_sub(n as u64),
            _ => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_needed_of_the_wanted_files() {
        const M: u64 = 1 << 20;
        let files = [(0, 10 * M), (1, 5 * M), (2, 100 * M), (3, 0)];
        let need = needed(4 * M..60 * M, &[(6 * M, 20 * M), (70 * M, 80 * M)]).expect("few");
        assert_eq!(need, [4 * M..6 * M, 20 * M..60 * M]);
        // File 1 is not wanted: file 2 begins at 10 MiB.
        let work = blocks(&files, &[0, 2, 3], &need);
        let block = |file, a, b| Block {
            file,
            at: a * M..b * M,
        };
        assert_eq!(work, [block(0, 4, 6), block(2, 10, 42), block(2, 42, 50)]);
        assert_eq!(files_of(&work), [0, 2]);
        assert!(blocks(&files, &[0], &needed(0..M, &[(0, M)]).expect("few")).is_empty());
        assert!(needed(0..M, &vec![(0, 1); MAX_HOLES + 1]).is_err());
    }

    #[test]
    fn peers_that_are_this_computer() {
        for a in [
            "127.0.0.1:1",
            "0.0.0.0:1",
            "[::1]:1",
            "[::ffff:127.0.0.1]:1",
            "[::ffff:0.0.0.0]:1",
        ] {
            assert!(own(&a.parse().expect("address")), "{a}");
        }
        assert!(!own(&"[::ffff:192.168.1.5]:1".parse().expect("address")));
    }
}
