//! Job model: requests, states and receipts.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::cookies::Cookies;
use crate::error::{JobError, TypesError};

/// Random identifier of one job (a `RequestKey` may map to many jobs over time).
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema), schema(value_type = String, format = Uuid))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobId(Uuid);

impl JobId {
    /// A fresh random id.
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for JobId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for JobId {
    type Err = TypesError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s)
            .map(Self)
            .map_err(|e| TypesError::InvalidValue(format!("job id {s:?}: {e}")))
    }
}

/// Where the bytes come from: HTTP(S), a video in pieces (HLS, DASH) or BitTorrent; more
/// variants (hf, s3, ...) arrive with later milestones.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// A plain `http://` or `https://` URL.
    Http {
        /// The URL as given by the caller.
        url: Url,
    },
    /// A video that a site sends in pieces, put together into one file. Called `hls`
    /// for the first kind of them; DASH is the same source.
    Hls {
        /// Address of the manifest: an HLS playlist or a DASH manifest, told apart by
        /// their content. Everything else is found out when the download runs, since
        /// the addresses of pieces often expire.
        url: Url,
        /// The largest picture height wanted; `None`: the best.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
        /// What to call the file, without its ending; `None`: after the address.
        /// Does not change the [`crate::RequestKey`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// A BitTorrent download: a magnet link, a `.torrent` file, or both.
    /// Only the info-hash identifies the source; `select` and `peers` do not
    /// change the [`crate::RequestKey`].
    Torrent {
        /// Info-hash v1, 40 lower-case hex digits.
        info_hash: String,
        /// The magnet link, if the torrent was added by one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        magnet: Option<String>,
        /// The `.torrent` file (base64), if the torrent was added by one.
        /// Left out of the views the API serves.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metainfo: Option<String>,
        /// Files to download (indices); `None` = all.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        select: Option<Vec<u32>>,
        /// Of those, the ones to download before the rest.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        first: Vec<u32>,
        /// Peers to try first (`host:port`), in addition to trackers and DHT.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        peers: Vec<String>,
    },
}

impl Source {
    /// A torrent from a magnet link.
    pub fn magnet(uri: &str) -> Result<Self, TypesError> {
        let m = crate::torrent::Magnet::parse(uri.trim())?;
        Ok(Source::Torrent {
            info_hash: m.info_hash,
            magnet: Some(uri.trim().to_string()),
            metainfo: None,
            select: None,
            first: Vec::new(),
            peers: Vec::new(),
        })
    }

    /// A torrent from the bytes of a `.torrent` file.
    pub fn torrent_file(bytes: &[u8]) -> Result<Self, TypesError> {
        use base64::Engine as _;
        Ok(Source::Torrent {
            info_hash: crate::torrent::info_hash_of_metainfo(bytes)?,
            magnet: None,
            metainfo: Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
            select: None,
            first: Vec::new(),
            peers: Vec::new(),
        })
    }

    /// Short text for logs and receipts: the URL, the magnet link or `torrent:<hash>`.
    pub fn display(&self) -> String {
        match self {
            Source::Http { url } | Source::Hls { url, .. } => url.to_string(),
            Source::Torrent {
                magnet: Some(m), ..
            } => m.clone(),
            Source::Torrent { info_hash, .. } => format!("torrent:{info_hash}"),
        }
    }

    /// True for videos in pieces.
    pub fn is_hls(&self) -> bool {
        matches!(self, Source::Hls { .. })
    }

    /// A video in pieces, from the address of its manifest, no higher than `height`.
    pub fn hls(url: &str, height: Option<u32>) -> Result<Self, TypesError> {
        match Self::http(url)? {
            Source::Http { url } => Ok(Source::Hls {
                url,
                height,
                name: None,
            }),
            other => Ok(other),
        }
    }

    /// True for BitTorrent sources.
    pub fn is_torrent(&self) -> bool {
        matches!(self, Source::Torrent { .. })
    }

    /// Parse an HTTP(S) URL into a source.
    pub fn http(url: &str) -> Result<Self, TypesError> {
        let url = Url::parse(url).map_err(|e| TypesError::InvalidUrl(format!("{url}: {e}")))?;
        match url.scheme() {
            "http" | "https" => Ok(Source::Http { url }),
            other => Err(TypesError::UnsupportedScheme(other.to_string())),
        }
    }
}

/// `JobState::Waiting` detail: the disk is full; free space and resume.
pub const WAIT_DISK_SPACE: &str = "disk_space";

/// `JobState::Waiting` detail: the same torrent is already running in another job
/// (one torrent, one folder); resume this job once the other has finished.
pub const WAIT_TORRENT_ACTIVE: &str = "torrent_active";

/// Where the finished file goes.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Destination {
    /// A directory; the file name comes from the server (Content-Disposition / URL).
    Dir {
        /// Target directory.
        #[cfg_attr(feature = "openapi", schema(value_type = String))]
        path: PathBuf,
    },
    /// An exact file path.
    File {
        /// Target file.
        #[cfg_attr(feature = "openapi", schema(value_type = String))]
        path: PathBuf,
    },
    /// No destination file: the blob stays in the content-addressed cache only.
    CacheOnly,
}

/// Supported digest algorithms.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HashAlgo {
    /// SHA-256 (what most publishers list).
    Sha256,
    /// BLAKE3 (our content address).
    Blake3,
    /// Git's id of a file (SHA-1 over a short header and the content). What sites that
    /// keep files in Git know about the small ones; not for files you must trust
    /// against an attacker.
    GitSha1,
}

impl HashAlgo {
    /// Hex digits of a digest.
    fn hex_len(self) -> usize {
        match self {
            HashAlgo::Sha256 | HashAlgo::Blake3 => 64,
            HashAlgo::GitSha1 => 40,
        }
    }
}

impl fmt::Display for HashAlgo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            HashAlgo::Sha256 => "sha256",
            HashAlgo::Blake3 => "blake3",
            HashAlgo::GitSha1 => "git_sha1",
        })
    }
}

/// An expected content digest (lower-case hex).
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digest {
    /// Algorithm.
    pub algo: HashAlgo,
    /// Lower-case hex string.
    pub hex: String,
}

impl Digest {
    /// Validate and normalise (lower-case) a hex digest.
    pub fn new(algo: HashAlgo, hex: &str) -> Result<Self, TypesError> {
        let hex = hex.trim().to_ascii_lowercase();
        let len = algo.hex_len();
        if hex.len() != len || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(TypesError::InvalidDigest(format!(
                "{algo} digest must be {len} hex characters"
            )));
        }
        Ok(Self { algo, hex })
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.algo, self.hex)
    }
}

/// Per-job knobs.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    /// Higher runs first (unused by the M0 engine, persisted for the queue).
    pub priority: i32,
    /// Maximum parallel connections for this job.
    pub connections: u32,
    /// Download speed cap in bytes per second, if any.
    pub max_bytes_per_sec: Option<u64>,
    /// Upload speed cap in bytes per second, if any (torrents only: an HTTP job does not upload).
    pub max_up_bytes_per_sec: Option<u64>,
    /// Retry budget: total transient failures tolerated per job.
    pub max_retries: u32,
    /// Compute the SHA-256 and BLAKE3 of the file. Unset: as the settings say (off
    /// unless switched on). They are always computed when the request needs them:
    /// an expected digest, or a cache-only download.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<bool>,
    /// Refuse the download when it is larger than this many bytes. Set by the daemon for
    /// agents with a size limit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_file_bytes: Option<u64>,
    /// Fetch a video or audio file from the front, so that it can be played while the rest
    /// arrives. Somewhat slower than parts all over the file. Torrents do so anyway.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub play_early: bool,
    /// Let other devices of the person help. This one still does it alone when they
    /// cannot, or would not make it faster.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub together: Option<crate::Together>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            priority: 0,
            connections: 8,
            max_bytes_per_sec: None,
            max_up_bytes_per_sec: None,
            max_retries: 10,
            hash: None,
            max_file_bytes: None,
            play_early: false,
            together: None,
        }
    }
}

/// A request to download something (architecture §4.2).
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRequest {
    /// Where the bytes come from.
    pub source: Source,
    /// Other `http(s)` addresses of the same file. Parts are fetched from all that prove
    /// to serve it; `source` must answer. They never get this request's cookies or headers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "openapi", schema(value_type = Vec<String>))]
    pub mirrors: Vec<Url>,
    /// Where they go.
    pub dest: Destination,
    /// Digest the caller expects, verified before the file is finalised.
    pub expect: Option<Digest>,
    /// Extra request headers (referer, ...). Secrets must be references, not values.
    // TODO(M1): secret references via the OS keyring.
    #[cfg_attr(feature = "openapi", schema(value_type = Vec<Vec<String>>))]
    pub headers: Vec<(String, String)>,
    /// Cookies for this job only (a per-job jar; never logged, not part of the `RequestKey`).
    #[serde(default, skip_serializing_if = "Cookies::is_empty")]
    #[cfg_attr(feature = "openapi", schema(value_type = Vec<String>))]
    pub cookies: Cookies,
    /// Scheduling policy.
    pub policy: Policy,
    /// Caller-chosen idempotency key.
    pub client_key: Option<String>,
}

impl JobRequest {
    /// A request for `url` into directory `dir` with defaults everywhere else.
    pub fn http_to_dir(url: &str, dir: impl Into<PathBuf>) -> Result<Self, TypesError> {
        Ok(Self::to_dir(Source::http(url)?, dir))
    }

    /// A request for `source` into directory `dir` with defaults everywhere else.
    pub fn to_dir(source: Source, dir: impl Into<PathBuf>) -> Self {
        Self {
            source,
            mirrors: Vec::new(),
            dest: Destination::Dir { path: dir.into() },
            expect: None,
            headers: Vec::new(),
            cookies: Cookies::default(),
            policy: Policy::default(),
            client_key: None,
        }
    }
}

/// Job lifecycle (architecture §4.2). Every transition is persisted first.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum JobState {
    /// Accepted, not started.
    Queued,
    /// Probing the server (HEAD + range probe).
    Resolving,
    /// Bytes are moving.
    Transferring,
    /// Final hash check.
    Verifying,
    /// Moving the file into place.
    Materialising,
    /// Finished successfully; a receipt exists.
    Done,
    /// Paused by the user.
    Paused,
    /// Waiting for a condition (e.g. [`WAIT_DISK_SPACE`]); progress is kept
    /// and the job is picked up again by the next run.
    Waiting(String),
    /// Terminal failure.
    Failed(JobError),
    /// Cancelled by the user.
    Cancelled,
}

impl JobState {
    /// Short stable tag stored in the DB `state` column.
    pub fn tag(&self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Resolving => "resolving",
            JobState::Transferring => "transferring",
            JobState::Verifying => "verifying",
            JobState::Materialising => "materialising",
            JobState::Done => "done",
            JobState::Paused => "paused",
            JobState::Waiting(_) => "waiting",
            JobState::Failed(_) => "failed",
            JobState::Cancelled => "cancelled",
        }
    }

    /// True for states that never change again.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            JobState::Done | JobState::Failed(_) | JobState::Cancelled
        )
    }

    /// True for states that mean "the engine was working on this when it stopped".
    pub fn is_in_flight(&self) -> bool {
        matches!(
            self,
            JobState::Resolving
                | JobState::Transferring
                | JobState::Verifying
                | JobState::Materialising
        )
    }
}

/// What the resolve step learned about the remote file; persisted so a
/// resumed job does not have to trust a fresh (possibly different) answer.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    /// URL after redirects; segment requests go here.
    pub final_url: String,
    /// Total size, if the server told us.
    pub size: Option<u64>,
    /// Whether ranged requests work (confirmed by a range probe).
    pub accepts_ranges: bool,
    /// Media type the server named (`text/html`), lower case and without parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Entity tag at resolve time.
    pub etag: Option<String>,
    /// `Last-Modified` at resolve time.
    pub last_modified: Option<String>,
    /// Sanitised file name chosen for the destination.
    pub filename: String,
    /// Path of the in-flight `.part` file.
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub part_path: PathBuf,
    /// Times this job has been restarted from zero.
    pub restarts: u32,
    /// Final destination path, chosen once when materialisation starts and
    /// persisted so a crash-and-retry overwrites the same file instead of
    /// creating `name (1)`.
    #[serde(default)]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>))]
    pub target: Option<PathBuf>,
    /// Which devices fetched what, if others were to help ([`Policy::together`]). Stays
    /// with the finished job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub together: Option<crate::TogetherInfo>,
}

/// Summary of a finished job (also the audit record for agents).
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    /// The job this receipt belongs to.
    pub job_id: JobId,
    /// URL as requested.
    pub source_url: String,
    /// URL after redirects.
    pub final_url: String,
    /// Final path of the file.
    #[cfg_attr(feature = "openapi", schema(value_type = String))]
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256, lower-case hex. Empty (absent in JSON) when no checksums were
    /// computed, which is the default: see [`Policy::hash`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    /// BLAKE3, lower-case hex. Empty (absent in JSON) like `sha256`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub blake3: String,
    /// `Some(true)` if an expected digest was given and matched.
    pub verified: Option<bool>,
    /// Server validator at resolve time.
    pub etag: Option<String>,
    /// Server `Last-Modified` at resolve time.
    pub last_modified: Option<String>,
    /// Unix milliseconds when the job started.
    pub started_at_ms: i64,
    /// Unix milliseconds when the job finished.
    pub finished_at_ms: i64,
    /// Body bytes fetched from the network in this process lifetime (resumed jobs may be < size).
    pub bytes_downloaded: u64,
    /// Number of times the download was restarted from zero (validator change, re-fetch).
    pub restarts: u32,
    /// True when the content came from the local cache without transferring a body.
    #[serde(default)]
    pub from_cache: bool,
    /// BitTorrent details (info-hashes, per-file digests); `None` for HTTP.
    /// For a torrent, `path` is the saved file (single-file torrent) or the
    /// folder, `size` the bytes of the selected files, and `sha256` / `blake3`
    /// the digest of the one file, or of the manifest `index<TAB>path<TAB>sha256<TAB>blake3<LF>`
    /// lines when there are several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub torrent: Option<crate::torrent::TorrentReceipt>,
    /// What the file checks found (a site-signed manifest, or a checksum file next to
    /// the download; `docs/file-checks.md`). `None` = not checked. Never blocks or
    /// changes the download. The JSON name is from the first design and stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<crate::PublisherCheck>,
}
