//! BitTorrent driver for NDM.
//!
//! The engine talks to a [`TorrentDriver`]; [`TorrentSession`] (feature
//! `librqbit`, on by default) implements it on top of librqbit. No librqbit
//! type appears in this crate's public API, so the library can be swapped
//! (libtorrent-rasterbar is the documented fallback) without touching callers.
//!
//! Seeding policy is *not* the driver's business: the engine decides when a
//! torrent is dropped from the swarm (by default the moment it finishes).

use std::net::SocketAddr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ndm_types::torrent::{PIECE_MAP_CELLS, TorrentInfo, TorrentLive};

#[cfg(feature = "librqbit")]
mod resume;
#[cfg(feature = "librqbit")]
mod rqbit;
#[cfg(feature = "librqbit")]
pub use rqbit::{LazySession, TorrentSession, create_torrent_file};

/// The smallest speed limit librqbit can enforce (its limiter works in 16 KiB blocks).
pub const MIN_LIMIT_BPS: u32 = 16 * 1024;

/// What can go wrong.
#[derive(Debug, thiserror::Error)]
pub enum TorrentError {
    /// The magnet link or `.torrent` file is not valid.
    #[error("{0}")]
    Invalid(String),
    /// The driver does not know this torrent.
    #[error("torrent {0} is not in the session")]
    Unknown(String),
    /// Metadata did not arrive in time (no peers, or the swarm is gone).
    #[error("no metadata after {0:?}: no peer answered")]
    Timeout(Duration),
    /// Anything else the library reported.
    #[error("{0}")]
    Other(String),
}

/// A torrent to add: a magnet link or the bytes of a `.torrent` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TorrentSource {
    /// `magnet:?xt=urn:btih:...`
    Magnet(String),
    /// The content of a `.torrent` file.
    File(Vec<u8>),
}

/// Parameters of [`TorrentDriver::add`].
#[derive(Debug, Clone)]
pub struct AddRequest {
    /// What to add.
    pub source: TorrentSource,
    /// The folder the files are written into (a multi-file torrent gets a sub-folder named after it).
    pub output_dir: PathBuf,
    /// Files to download (`None` = all).
    pub only_files: Option<Vec<u32>>,
    /// Peers to try first, in addition to trackers and DHT.
    pub peers: Vec<SocketAddr>,
    /// How long to wait for the metadata of a magnet link.
    pub metadata_timeout: Duration,
    /// Speed limits of this torrent alone (on top of the session's).
    pub limits: Limits,
}

/// What [`TorrentDriver::add`] and [`TorrentDriver::inspect`] learned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    /// Files and sizes; every file is marked selected unless the request said otherwise.
    pub info: TorrentInfo,
    /// The complete `.torrent` file (rebuilt from the swarm's metadata for a magnet link).
    pub metainfo: Vec<u8>,
    /// The folder the file paths in `info` are relative to: the request's
    /// `output_dir`, plus the torrent name for a multi-file torrent.
    pub data_root: PathBuf,
}

/// Where a torrent is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Checking the files that are already on disk.
    Checking,
    /// Downloading (or waiting for peers).
    Downloading,
    /// Everything selected is there and verified.
    Finished,
    /// Stopped (paused).
    Paused,
    /// The library gave up on this torrent.
    Error,
}

/// A snapshot of one torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Where it is.
    pub phase: Phase,
    /// Verified bytes of the selected files.
    pub done: u64,
    /// Bytes of the selected files.
    pub total: u64,
    /// Bytes fetched from the network since this session added the torrent
    /// (small after a resume: verified data on disk is not fetched again).
    pub fetched: u64,
    /// Peers, speeds, per-file progress and the piece map.
    pub live: TorrentLive,
    /// The error text when `phase` is [`Phase::Error`].
    pub error: Option<String>,
}

/// The files a torrent works on, put end to end in the order of their index, and what of
/// that is not there yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wanted {
    /// Index and size of each of them.
    pub files: Vec<(u32, u64)>,
    /// Ranges of bytes that are missing, in order and apart from each other.
    pub missing: Vec<Range<u64>>,
}

/// Speed limits in bytes per second (`None` = unlimited). Session-wide, or for one torrent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    /// Download limit.
    pub down_bps: Option<u32>,
    /// Upload limit.
    pub up_bps: Option<u32>,
}

/// Settings of a [`TorrentSession`].
#[derive(Debug, Clone)]
pub struct TorrentConfig {
    /// Scratch folder of the driver (DHT routing table).
    pub state_dir: PathBuf,
    /// Address to accept peer connections on (port 0 = any).
    pub listen: SocketAddr,
    /// Use the DHT (magnet links need it unless a tracker or peer is given).
    pub dht: bool,
    /// Talk to trackers.
    pub trackers: bool,
    /// Local service discovery (multicast on the LAN).
    pub lsd: bool,
    /// Ask the router to open the listen port (UPnP).
    pub upnp: bool,
    /// Peer connections per torrent.
    pub peer_limit: Option<usize>,
    /// Session-wide speed limits.
    pub limits: Limits,
    /// Skip the full hash check when a torrent comes back with its files untouched (see `resume.rs`).
    pub fast_resume: bool,
    /// How many readers ([`TorrentDriver::read_file`]) will be open all the time. Each one
    /// keeps a slot for work on the disk, of which there are few.
    pub readers: usize,
}

impl TorrentConfig {
    /// Defaults for a real daemon: DHT and trackers on, no UPnP, no LAN multicast.
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            listen: SocketAddr::from(([0, 0, 0, 0], 0)),
            dht: true,
            trackers: true,
            lsd: false,
            upnp: false,
            peer_limit: Some(80),
            limits: Limits::default(),
            fast_resume: true,
            readers: 0,
        }
    }

    /// A closed world for tests: loopback only, no DHT, no trackers, no multicast.
    pub fn local(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            dht: false,
            trackers: false,
            peer_limit: None,
            ..Self::new(state_dir)
        }
    }
}

/// Reads one file of a torrent. Reading waits for bytes that are not there and has them
/// fetched before others, wherever the reader is.
pub trait FileReader: tokio::io::AsyncRead + tokio::io::AsyncSeek + Send + Unpin {}

impl<T: tokio::io::AsyncRead + tokio::io::AsyncSeek + Send + Unpin> FileReader for T {}

/// What the engine needs from a BitTorrent library.
#[async_trait]
pub trait TorrentDriver: Send + Sync {
    /// Read the file list without downloading anything (a magnet link needs
    /// the swarm for it, up to `metadata_timeout`).
    async fn inspect(&self, req: &AddRequest) -> Result<Metadata, TorrentError>;

    /// Add the torrent and start it, resuming whatever is already in
    /// `output_dir` (existing data is verified, not trusted). Returns once the
    /// metadata is known. Adding a torrent that is already in the session is not an error.
    async fn add(&self, req: &AddRequest) -> Result<Metadata, TorrentError>;

    /// [`Self::add`] with the data in `root` instead of the place the request would give: the
    /// folder the file paths are relative to. The caller has made sure that nothing there
    /// is somebody else's, or that the files are this torrent's from an earlier run.
    async fn add_at(&self, req: &AddRequest, root: &Path) -> Result<Metadata, TorrentError>;

    /// Drop what is saved for a fast resume of a torrent that is not in the session.
    fn forget(&self, _info_hash: &str) {}

    /// A snapshot of a torrent in the session.
    async fn status(&self, info_hash: &str) -> Result<Status, TorrentError>;

    /// Download exactly these files from now on.
    async fn select_files(&self, info_hash: &str, files: &[u32]) -> Result<(), TorrentError>;

    /// Read one file (by index) while the torrent runs.
    async fn read_file(
        &self,
        info_hash: &str,
        file: u32,
    ) -> Result<Box<dyn FileReader>, TorrentError>;

    /// Stop transferring but keep the torrent in the session.
    async fn pause(&self, info_hash: &str) -> Result<(), TorrentError>;

    /// Continue a paused torrent.
    async fn resume(&self, info_hash: &str) -> Result<(), TorrentError>;

    /// Drop the torrent from the session (it stops uploading and downloading),
    /// optionally deleting the files it wrote.
    async fn remove(&self, info_hash: &str, delete_data: bool) -> Result<(), TorrentError>;

    /// Addresses of peers the torrent is connected to.
    fn peers(&self, _info_hash: &str) -> Vec<SocketAddr> {
        Vec::new()
    }

    /// What is wanted of a torrent and what of it is missing, to the piece.
    async fn wanted(&self, info_hash: &str) -> Result<Wanted, TorrentError> {
        Err(TorrentError::Unknown(info_hash.to_string()))
    }

    /// The address peers can connect to, if the driver accepts connections.
    fn listen_addr(&self) -> Option<SocketAddr> {
        None
    }

    /// Change the session-wide speed limits.
    fn set_limits(&self, limits: Limits);

    /// Change the limits of one torrent of this session. librqbit fixes a
    /// torrent's limits when it is added, so a running torrent is taken out
    /// and added again (a fast resume makes that a moment's work); its
    /// counters carry over. Unknown torrent: [`TorrentError::Unknown`].
    async fn set_torrent_limits(&self, info_hash: &str, limits: Limits)
    -> Result<(), TorrentError>;

    /// Stop everything.
    async fn shutdown(&self);
}

/// Where the engine gets its driver from. The driver is created on first use:
/// a daemon that never sees a torrent opens no listening port and never
/// contacts the DHT.
#[async_trait]
pub trait TorrentProvider: Send + Sync {
    /// The driver, created if this is the first use.
    async fn driver(&self) -> Result<Arc<dyn TorrentDriver>, TorrentError>;

    /// The driver if it already exists.
    fn current(&self) -> Option<Arc<dyn TorrentDriver>>;

    /// Speed limits: remembered for a driver that does not exist yet, applied to one that does.
    fn set_limits(&self, limits: Limits);

    /// Drop what is saved for a fast resume of a torrent, without starting anything.
    fn forget(&self, _info_hash: &str) {}

    /// Stop the driver if it was ever created.
    async fn shutdown(&self);
}

/// A provider around a driver that already exists.
pub struct FixedProvider(pub Arc<dyn TorrentDriver>);

#[async_trait]
impl TorrentProvider for FixedProvider {
    async fn driver(&self) -> Result<Arc<dyn TorrentDriver>, TorrentError> {
        Ok(Arc::clone(&self.0))
    }

    fn current(&self) -> Option<Arc<dyn TorrentDriver>> {
        Some(Arc::clone(&self.0))
    }

    fn set_limits(&self, limits: Limits) {
        self.0.set_limits(limits);
    }

    fn forget(&self, info_hash: &str) {
        self.0.forget(info_hash);
    }

    async fn shutdown(&self) {
        self.0.shutdown().await;
    }
}

/// Whether a new torrent's file names can be written as they are. The library writes them
/// itself, so one that cannot is a reason to refuse the torrent. `single` says that the
/// torrent is one file, which lands in a folder the person also uses.
pub fn check_names(info: &TorrentInfo, single: bool) -> Result<(), TorrentError> {
    check_names_for(info, single, cfg!(windows))
}

fn check_names_for(info: &TorrentInfo, single: bool, windows: bool) -> Result<(), TorrentError> {
    for f in &info.files {
        // `name` is the cleaned one: a single file that differs from it has a leading dot,
        // a space at an end or another character that was taken out.
        let disguised = f.path.chars().any(|c| c.is_control() || reorders_text(c))
            || (single && (f.path != info.name || f.path.starts_with('.')));
        let unwritable = windows
            && f.path
                .split('/')
                .any(|part| part.ends_with(['.', ' ']) || is_reserved_name(part));
        if disguised || unwritable {
            return Err(TorrentError::Invalid(format!(
                "the torrent has a file name that is hidden, disguised or not allowed here: {:?}",
                f.path
            )));
        }
    }
    Ok(())
}

/// The folder for a torrent called `name`: a name every system can make, and short enough
/// to take a number.
pub fn folder_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_control() || reorders_text(c) || matches!(c, '/' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect();
    while out.len() > 200 {
        out.pop();
    }
    let out = out.trim_end_matches(['.', ' ']);
    if out.is_empty() {
        "torrent".into()
    } else if is_reserved_name(out) {
        format!("_{out}")
    } else {
        out.into()
    }
}

/// Characters that reorder text and can disguise an extension.
pub(crate) fn reorders_text(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A device name of Windows (`CON`, `com1.txt`, `LPT9 .log`, ...).
fn is_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end();
    let stem = stem.to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    stem.strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            let mut c = n.chars();
            matches!(c.next(), Some('0'..='9' | '¹' | '²' | '³')) && c.next().is_none()
        })
}

/// Squeeze a piece bitmap into at most [`PIECE_MAP_CELLS`] cells.
/// `have(i)` says whether piece `i` is present.
pub fn piece_map(pieces: u32, have: impl Fn(u32) -> bool) -> Vec<u8> {
    if pieces == 0 {
        return Vec::new();
    }
    let cells = (pieces as usize).min(PIECE_MAP_CELLS);
    (0..cells)
        .map(|c| {
            let lo = u32::try_from(c * pieces as usize / cells).unwrap_or(u32::MAX);
            let hi = u32::try_from((c + 1) * pieces as usize / cells).unwrap_or(u32::MAX);
            let hi = hi.max(lo + 1);
            let got = (lo..hi).filter(|&p| have(p)).count();
            u8::try_from(got * 255 / (hi - lo) as usize).unwrap_or(255)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piece_map_is_small_and_proportional() {
        let map = piece_map(1000, |p| p < 500);
        assert_eq!(map.len(), PIECE_MAP_CELLS);
        assert_eq!(map[0], 255);
        assert_eq!(map[PIECE_MAP_CELLS - 1], 0);
        let full = map.iter().filter(|&&c| c == 255).count();
        assert!((126..=129).contains(&full), "{full}");
    }

    fn info(name: &str, path: &str) -> TorrentInfo {
        TorrentInfo {
            info_hash: String::new(),
            info_hash_v2: None,
            name: name.into(),
            piece_length: 1,
            piece_count: 1,
            total_size: 1,
            private: false,
            files: vec![ndm_types::torrent::TorrentFile {
                index: 0,
                path: path.into(),
                size: 1,
                selected: true,
                first: false,
            }],
        }
    }

    #[test]
    fn hidden_and_disguised_names_are_refused() {
        let ok =
            |path, single, windows| check_names_for(&info("a.txt", path), single, windows).is_ok();
        assert!(ok("a.txt", true, true));
        for bad in ["a\u{202e}txt.exe", "a\u{2066}", "a\nb", "sub/\u{202a}"] {
            assert!(!ok(bad, false, false), "{bad:?}");
        }
        // One file: it must not be hidden, or anything else than the name shown.
        assert!(!check_names_for(&info(".bashrc", ".bashrc"), true, false).is_ok());
        assert!(!ok(".a.txt", true, false));
        assert!(!ok("a.txt ", true, false));
        assert!(ok(".hidden", false, false), "inside its own folder");
        for bad in ["CON", "x/com1.txt", "lpt9 .log", "a./b", "b "] {
            assert!(!ok(bad, false, true), "{bad:?}");
            assert!(ok(bad, false, false), "{bad:?} is a plain name elsewhere");
        }
        assert!(ok("console/com10/a.b", false, true));
    }

    #[test]
    fn folder_names_can_be_made_everywhere() {
        assert_eq!(folder_name("Photos"), "Photos");
        assert_eq!(folder_name("Photos. . "), "Photos");
        assert_eq!(folder_name("nul.d"), "_nul.d");
        assert_eq!(folder_name("a\u{202e}b"), "a_b");
        assert_eq!(folder_name("..."), "torrent");
        assert!(folder_name(&"é".repeat(300)).len() <= 200);
    }

    #[test]
    fn few_pieces_get_one_cell_each() {
        assert_eq!(piece_map(3, |p| p == 1), vec![0, 255, 0]);
        assert!(piece_map(0, |_| true).is_empty());
    }
}
