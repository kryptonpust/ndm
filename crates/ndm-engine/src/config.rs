//! Engine configuration. Every timing is injectable so tests run in milliseconds.

use std::path::PathBuf;
use std::time::Duration;

use crate::cas::CacheConfig;

/// Tunables for the transfer engine.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Hard cap on connections per job (the job's policy can only lower it).
    pub max_connections: u32,
    /// Smallest range worth splitting off or starting a connection for.
    pub min_split_size: u64,
    /// How often segment progress is flushed (`fdatasync`) and written to the store.
    pub checkpoint_interval: Duration,
    /// First retry delay (exponential with jitter).
    pub backoff_min: Duration,
    /// Longest retry delay.
    pub backoff_max: Duration,
    /// Longest `Retry-After` we are willing to honour.
    pub max_retry_after: Duration,
    /// Restarts from zero tolerated per job (validator change, no-range fallback, ...).
    pub max_restarts: u32,
    /// Jobs [`crate::Engine::run_queue`] runs at the same time.
    pub max_concurrent_jobs: usize,
    /// Simultaneous HTTP requests across all jobs.
    pub max_global_connections: usize,
    /// Concurrent connections allowed to one host across all jobs.
    pub per_host_connections: usize,
    /// New requests per second allowed to one host.
    pub host_requests_per_sec: u32,
    /// Global download cap in bytes per second.
    pub global_bytes_per_sec: Option<u64>,
    /// TCP/TLS connect timeout.
    pub connect_timeout: Duration,
    /// Abort a body read that makes no progress for this long.
    pub read_timeout: Duration,
    /// Replace a connection that is quiet for this long while there is another to
    /// carry on with (doubled each time in a row; at least four times the server's
    /// usual response time). At or above `read_timeout` it is off.
    pub stall_timeout: Duration,
    /// Test hook: sleep this long inside materialisation (before placing the
    /// file and between registering the blob and writing the destination) so
    /// crash tests can land kills in that window. Always zero in production.
    #[doc(hidden)]
    pub debug_materialise_delay: Duration,
    /// Test hook: names that resolve to the given address, so that a local test
    /// server can stand for a public site. Always empty in production.
    #[doc(hidden)]
    pub debug_resolve: Vec<(String, std::net::SocketAddr)>,
    /// About how many bytes of a video's pieces a job holds in memory at once. The
    /// piece to be written next is always taken, however large.
    pub hls_buffer_bytes: u64,
    /// Frontier-hasher checkpoint granularity in bytes (power of two, ≥ 1024).
    pub hash_block: u64,
    /// How often the frontier hasher polls for new contiguous bytes.
    pub hasher_poll: Duration,
    /// Ignore `HTTP(S)_PROXY` and the system proxy (tests).
    pub no_proxy: bool,
    /// `User-Agent` header.
    pub user_agent: String,
    /// Content-addressed cache; `None` disables dedup and `CacheOnly` jobs.
    pub cache: Option<CacheConfig>,
    /// A cache entry (or finished job) confirmed this recently is reused
    /// without even a `HEAD`. Zero = always check.
    pub freshness_window: Duration,
    /// Compute the SHA-256 and BLAKE3 of downloads whose request does not say
    /// (`Policy::hash`). Off by default: hashing is the slowest part of a fast or
    /// large download. Without them a file is not entered in the cache.
    pub hash_files: bool,
    /// The file checks of finished HTTPS downloads (`docs/file-checks.md`).
    pub file_checks: FileChecksConfig,
    /// Smallest file for which other devices are asked to help.
    pub together_min_size: u64,
    /// A torrent with less than this left to fetch gets no help from other devices: they
    /// would hardly have begun when it is done.
    pub together_torrent_min_size: u64,
    /// Take YouTube videos, through `yt-dlp`. `None`: that
    /// site is closed. Only the desktop programs set it; the Android build has no code
    /// for it.
    pub youtube: Option<YouTubeConfig>,
}

/// How YouTube videos are taken.
#[derive(Debug, Clone, Default)]
pub struct YouTubeConfig {
    /// The `yt-dlp` program to use, whatever else there is.
    pub program: Option<PathBuf>,
    /// A folder for NDM's own `yt-dlp`, which is then fetched when it is needed and kept
    /// up to date. `None`: only what is in the usual places.
    pub keep_in: Option<PathBuf>,
}

/// Which file checks run, and the test hook that lets them run over plain HTTP. The
/// two switches are the daemon's `checks.*` settings and can be changed while the
/// engine runs ([`crate::Engine::set_file_checks`]).
#[derive(Debug, Clone)]
pub struct FileChecksConfig {
    /// Look for a signed manifest on the download's site (`checks.site_manifest`).
    pub site_manifest: bool,
    /// Look for a checksum file beside the download (`checks.checksum_files`).
    pub checksum_files: bool,
    /// Tests only: also check downloads from plain `http://` servers (the local test
    /// servers). Production never sets this; checks only ever go to `https://`.
    #[doc(hidden)]
    pub allow_insecure_http: bool,
}

impl Default for FileChecksConfig {
    fn default() -> Self {
        Self {
            site_manifest: true,
            checksum_files: true,
            allow_insecure_http: false,
        }
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_connections: 16,
            min_split_size: 1 << 20,
            checkpoint_interval: Duration::from_secs(2),
            backoff_min: Duration::from_millis(500),
            backoff_max: Duration::from_secs(30),
            max_retry_after: Duration::from_secs(120),
            max_restarts: 3,
            max_concurrent_jobs: 4,
            max_global_connections: 64,
            per_host_connections: 16,
            host_requests_per_sec: 20,
            global_bytes_per_sec: None,
            connect_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(30),
            stall_timeout: Duration::from_secs(2),
            debug_materialise_delay: Duration::ZERO,
            debug_resolve: Vec::new(),
            hls_buffer_bytes: 128 << 20,
            hash_block: crate::hasher::DEFAULT_BLOCK,
            hasher_poll: Duration::from_millis(20),
            no_proxy: false,
            user_agent: format!("ndm/{}", env!("CARGO_PKG_VERSION")),
            cache: None,
            freshness_window: Duration::ZERO,
            hash_files: false,
            file_checks: FileChecksConfig::default(),
            together_min_size: crate::together::MIN_SIZE,
            together_torrent_min_size: 256 << 20,
            youtube: None,
        }
    }
}
