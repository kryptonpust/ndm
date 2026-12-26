//! JSON types of the local API. Everything here derives `ToSchema`, so the
//! OpenAPI document served at `/openapi.json` is generated from these types.

use ndm_types::automation::JobAutomation;
use ndm_types::torrent::{SeedPolicy, TorrentInfo, TorrentLive};
use ndm_types::{
    AgentLimits, ClientScope, Cookies, JobId, JobRequest, JobState, Policy, Receipt, Resolved,
    Source,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Version of the HTTP API. The daemon and its client must agree exactly;
/// bump it for any incompatible change.
pub const API_VERSION: u32 = 1;

/// `GET /version`: what the client checks before anything else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VersionInfo {
    /// [`API_VERSION`] of the daemon.
    pub api_version: u32,
    /// Crate version of the daemon build (informational).
    pub daemon_version: String,
    /// Random id of this daemon run. Event sequence numbers are only
    /// comparable within one epoch.
    pub epoch: String,
    /// Process id of the daemon.
    pub pid: u32,
    /// When the daemon started (unix ms).
    pub started_at_ms: i64,
}

/// One part (byte range) of a job and how far it is; drives the segmented progress bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PartView {
    /// First byte of the part.
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
    /// Bytes written from `start`.
    pub done: u64,
    /// A connection is fetching this part right now.
    pub active: bool,
}

/// Live numbers of a job (also sent as `job_progress` events, at most 4 Hz per job).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProgressView {
    /// The job.
    pub job_id: JobId,
    /// Bytes written so far.
    pub bytes_done: u64,
    /// Total size when known.
    pub total: Option<u64>,
    /// `resolving`, `transferring`, `verifying`, ... (empty when idle).
    pub phase: String,
    /// Smoothed speed in bytes per second (0 when not transferring).
    pub speed_bps: u64,
    /// File name chosen for the download (empty until resolved).
    pub filename: String,
    /// The parts of the file and how far each is. Empty when unknown (not
    /// planned yet, finished, or a transfer without ranges).
    #[serde(default)]
    pub parts: Vec<PartView>,
    /// Peers, speeds, per-file progress and the piece map of a torrent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub torrent: Option<TorrentLive>,
}

/// A job as the API shows it. Cookies and secret-looking headers are redacted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobView {
    /// Job id.
    pub id: JobId,
    /// Current state.
    pub state: JobState,
    /// The request (cookies removed, `Authorization`-style header values masked).
    pub request: JobRequest,
    /// What the resolve step learned, once known.
    pub resolved: Option<Resolved>,
    /// Present once the job is `done`.
    pub receipt: Option<Receipt>,
    /// Live or last known progress.
    pub progress: ProgressView,
    /// What a torrent job contains and which files are selected (torrents only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub torrent: Option<TorrentInfo>,
    /// What keeps this job from starting yet (schedule, window, conditions);
    /// unset when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<JobAutomation>,
    /// When a waiting job is next worth looking at (unix ms): its start time
    /// or the opening of its window. Unset when it waits for a condition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_start_ms: Option<i64>,
    /// Creation time (unix ms).
    pub created_at_ms: i64,
    /// Last state change (unix ms).
    pub updated_at_ms: i64,
}

/// `POST /jobs` body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SubmitRequest {
    /// What to download. Idempotent: the same request (same `RequestKey`)
    /// returns the existing active or finished job (architecture §4.2).
    pub request: JobRequest,
    /// Start a new job even if an identical one exists.
    #[serde(default)]
    pub force: bool,
    /// When the job may start and under which conditions. Unset: the
    /// default conditions from `GET /automation` apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<JobAutomation>,
}

/// `POST /jobs` answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SubmitResponse {
    /// The new or existing job.
    pub job: JobView,
    /// False when an existing job was returned (idempotent replay).
    pub created: bool,
}

/// `GET /jobs` answer: a snapshot plus the event cursor it corresponds to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JobList {
    /// Daemon run this snapshot belongs to.
    pub epoch: String,
    /// Sequence number of the last event already reflected in `jobs`.
    /// Subscribe to `/events` with `Last-Event-ID: <epoch>:<seq>` to continue without a gap.
    pub seq: u64,
    /// All jobs, newest first.
    pub jobs: Vec<JobView>,
}

/// User-visible settings (`GET`/`PUT /settings`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Settings {
    /// Jobs transferring at the same time (1..=64). Applied immediately.
    pub max_concurrent_jobs: u32,
    /// Where the UI proposes to save files (the daemon does not use it).
    pub default_download_dir: Option<String>,
    /// Global speed cap in bytes per second. Applied immediately (a download
    /// window's cap can lower it while the window is open).
    pub global_bytes_per_sec: Option<u64>,
    /// Default per-job policy for new downloads started from a UI.
    pub default_policy: Policy,
    /// BitTorrent settings.
    pub torrent: TorrentSettings,
    /// The file checks of finished downloads.
    pub checks: ChecksSettings,
    /// Fetch `yt-dlp`, which YouTube videos need, from its project and keep it up to date
    /// (about once a day while it is used). Off: only what is on the computer already.
    pub update_yt_dlp: bool,
}

/// What NDM may ask a download's own site after a download finishes (`docs/file-checks.md`).
/// The first two are on by default and cost one small request to the same host each
/// (up to four for checksum files); neither is ever sent anywhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct ChecksSettings {
    /// Look for a manifest the site signed (`/.well-known/ndm-manifest.json`).
    pub site_manifest: bool,
    /// Look for a checksum file published next to the download (`name.sha256`, `SHA256SUMS`, ...).
    pub checksum_files: bool,
    /// Compute the SHA-256 and BLAKE3 of every download that does not say otherwise.
    /// Off by default: large files take longer to finish. It also fills the cache.
    pub compute_hashes: bool,
}

impl Default for ChecksSettings {
    fn default() -> Self {
        Self {
            site_manifest: true,
            checksum_files: true,
            compute_hashes: false,
        }
    }
}

/// BitTorrent settings. NDM is not a seeding box: by default a torrent leaves
/// the swarm the moment its download finishes, so uploads happen only while
/// downloading (BitTorrent needs that to work at all). Setting a ratio or a
/// time keeps finished torrents seeding until the first limit is reached: a
/// privacy and bandwidth choice the user makes explicitly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct TorrentSettings {
    /// When to stop seeding a finished torrent (both unset = stop at once).
    pub seed: SeedPolicy,
    /// Session download limit in bytes per second (at least 16384). Unset = unlimited.
    pub download_limit_bps: Option<u32>,
    /// Session upload limit in bytes per second (at least 16384). Unset = unlimited.
    pub upload_limit_bps: Option<u32>,
}

/// `POST /torrents/inspect` body: read a torrent's file list without starting it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct InspectRequest {
    /// A `Source::Torrent` (magnet link or `.torrent` file).
    pub source: Source,
}

/// `POST /videos/inspect` body: ask which qualities a video in pieces offers, without
/// downloading it. `headers` and `cookies` are those the job would have.
#[derive(Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct InspectVideoRequest {
    /// Address of the playlist or manifest.
    pub url: String,
    /// Extra request headers (referer, ...).
    #[serde(default)]
    #[schema(value_type = Vec<Vec<String>>)]
    pub headers: Vec<(String, String)>,
    /// Cookies for this request only.
    #[serde(default, skip_serializing_if = "Cookies::is_empty")]
    #[schema(value_type = Vec<String>)]
    pub cookies: Cookies,
}

impl std::fmt::Debug for InspectVideoRequest {
    /// Without the address, headers and cookies, which may carry secrets.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InspectVideoRequest(..)")
    }
}

/// `PUT /jobs/{id}/files` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SelectFiles {
    /// The files to download (indices from the job's torrent info); all others are skipped.
    /// For a finished torrent: the files to add; what it has stays.
    pub files: Vec<u32>,
    /// Of those, the ones to download before the rest. Unset: as it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<Vec<u32>>,
}

/// `POST /jobs/{id}/play` body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlayRequest {
    /// Which file of a torrent (its index). Unset: the main video or audio file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<u32>,
}

/// `PUT /jobs/{id}/play-early` body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlayEarly {
    /// Fetch the file from the front, so that it can be played while the rest arrives.
    pub on: bool,
}

/// `PUT /jobs/{id}/helpers` body: may the person's other devices help from now on?
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SetHelpers {
    /// The devices that may help; `{}` for all that are willing. Unset: only this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub together: Option<ndm_types::Together>,
}

/// `POST /jobs/{id}/play` answer: what to give a media player.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlayLink {
    /// An address on this computer that works while the daemon runs. Whoever has it can
    /// read the file.
    pub url: String,
    /// The file's name.
    pub name: String,
    /// Its type, for example `video/mp4`.
    pub media_type: String,
}

/// `PUT /jobs/{id}/limits` body: the job's own speed caps. Both fields are
/// replaced; a missing or null one means no cap.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SetLimits {
    /// Download cap in bytes per second (at least 1; a torrent needs at least 16384).
    #[serde(default)]
    pub down_bytes_per_sec: Option<u64>,
    /// Upload cap in bytes per second (torrents only; at least 16384).
    #[serde(default)]
    pub up_bytes_per_sec: Option<u64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_concurrent_jobs: 4,
            default_download_dir: None,
            global_bytes_per_sec: None,
            default_policy: Policy::default(),
            torrent: TorrentSettings::default(),
            checks: ChecksSettings::default(),
            update_yt_dlp: true,
        }
    }
}

impl Settings {
    /// Check the constraints; the message is shown to the user.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=64).contains(&self.max_concurrent_jobs) {
            return Err("max_concurrent_jobs must be between 1 and 64".into());
        }
        if self.global_bytes_per_sec == Some(0) {
            return Err("global_bytes_per_sec must be positive (omit it for no limit)".into());
        }
        if self.default_policy.connections == 0 {
            return Err("default_policy.connections must be at least 1".into());
        }
        let t = &self.torrent;
        if t.seed.ratio_percent == Some(0) || t.seed.minutes == Some(0) {
            return Err(
                "torrent seed ratio and minutes must be positive (omit them to stop at once)"
                    .into(),
            );
        }
        for (name, v) in [
            ("download_limit_bps", t.download_limit_bps),
            ("upload_limit_bps", t.upload_limit_bps),
        ] {
            if v.is_some_and(|v| v < 16_384) {
                return Err(format!(
                    "torrent {name} must be at least 16384 (omit it for no limit)"
                ));
            }
        }
        Ok(())
    }
}

/// One change, as seen on `GET /events`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A job was created.
    JobAdded {
        /// The new job.
        job: JobView,
    },
    /// A job's state (or other stored fields) changed.
    JobChanged {
        /// The job after the change.
        job: JobView,
    },
    /// Throughput numbers of a running job (coalesced to 4 Hz per job).
    JobProgress {
        /// The numbers.
        progress: ProgressView,
    },
    /// A job was deleted.
    JobRemoved {
        /// Its id.
        id: JobId,
    },
    /// Settings were replaced.
    SettingsChanged {
        /// The new settings.
        settings: Settings,
    },
    /// Download windows, default conditions or watched folders changed (read
    /// `GET /automation` again). Carries no data.
    AutomationChanged,
}

impl Event {
    /// SSE `event:` name.
    pub fn kind(&self) -> &'static str {
        match self {
            Event::JobAdded { .. } => "job_added",
            Event::JobChanged { .. } => "job_changed",
            Event::JobProgress { .. } => "job_progress",
            Event::JobRemoved { .. } => "job_removed",
            Event::SettingsChanged { .. } => "settings_changed",
            Event::AutomationChanged => "automation_changed",
        }
    }
}

/// An event with its place in the stream. SSE `id:` is `<epoch>:<seq>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EventEnvelope {
    /// Daemon run that produced it.
    pub epoch: String,
    /// Strictly increasing within an epoch, starting at 1.
    pub seq: u64,
    /// When it happened (unix ms).
    pub at_ms: i64,
    /// What happened.
    pub event: Event,
}

impl EventEnvelope {
    /// The SSE id (and `Last-Event-ID` value) of this event.
    pub fn id(&self) -> String {
        format!("{}:{}", self.epoch, self.seq)
    }
}

/// Parse an SSE id of the form `<epoch>:<seq>`.
pub fn parse_event_id(id: &str) -> Option<(String, u64)> {
    let (epoch, seq) = id.rsplit_once(':')?;
    Some((epoch.to_owned(), seq.parse().ok()?))
}

/// Data of the SSE `hello` event, sent first on every stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Hello {
    /// Daemon run.
    pub epoch: String,
    /// Last sequence number issued so far.
    pub seq: u64,
    /// [`API_VERSION`].
    pub api_version: u32,
}

/// Data of the SSE `resync` event: the requested resume point cannot be
/// served (other epoch, or too old); re-fetch `GET /jobs` and continue from its `seq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Resync {
    /// Why the replay was refused.
    pub reason: String,
}

/// A registered client token (never the token itself).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TokenInfo {
    /// Id used to revoke.
    pub id: String,
    /// Label.
    pub name: String,
    /// Scope.
    pub scope: ClientScope,
    /// Creation time (unix ms).
    pub created_at_ms: i64,
    /// Last use (unix ms), if any.
    pub last_used_ms: Option<i64>,
    /// An agent's limits; unset for other scopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<AgentLimits>,
}

/// `POST /tokens` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CreateToken {
    /// Label for the new client.
    pub name: String,
    /// Scope of the new client.
    pub scope: ClientScope,
    /// Limits of a new agent, in force before its token is first used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<AgentLimits>,
}

/// `POST /tokens` answer: the only time the token is shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CreatedToken {
    /// The new client.
    pub info: TokenInfo,
    /// The bearer token. Not recoverable later.
    pub token: String,
}

/// What `DELETE /jobs/{id}` does with the downloaded (or partial) file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeleteMode {
    /// Forget the job. A finished download's file is kept; a partial file is removed.
    #[default]
    ListOnly,
    /// Forget the job and move its file (or partial file) to the operating system's trash.
    Trash,
    /// Forget the job and delete its file (or partial file) for good.
    Permanent,
}

impl DeleteMode {
    /// The wire spelling (`list_only`, `trash`, `permanent`).
    pub fn as_str(self) -> &'static str {
        match self {
            DeleteMode::ListOnly => "list_only",
            DeleteMode::Trash => "trash",
            DeleteMode::Permanent => "permanent",
        }
    }
}

/// What happened to the file when a job was deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileFate {
    /// Left where it is (list-only on a finished download; or the file is
    /// shared with another job or owned by the cache).
    Kept,
    /// Moved to the trash.
    Trashed,
    /// Deleted.
    Deleted,
    /// There was no file (never created, or already gone).
    Absent,
}

/// Answer of `DELETE /jobs/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeleteOutcome {
    /// The mode that was applied.
    pub mode: DeleteMode,
    /// What happened to the file.
    pub file: FileFate,
    /// The file the daemon acted on, if any.
    pub path: Option<String>,
    /// True when `POST /jobs/{id}/restore` can bring the job (and its file) back for a short while.
    pub undoable: bool,
}

/// Machine-readable error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Missing or unknown bearer token (HTTP 401).
    Unauthorized,
    /// The token's scope does not allow this (HTTP 403).
    Forbidden,
    /// No such job or token (HTTP 404).
    NotFound,
    /// Malformed or invalid input (HTTP 400).
    BadRequest,
    /// The job is in a state that does not allow this (HTTP 409).
    Conflict,
    /// Anything else (HTTP 500).
    Internal,
}

/// Error body: `{"error": {"code": "...", "message": "..."}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApiError {
    /// The error.
    pub error: ApiErrorDetail,
}

/// Inner part of [`ApiError`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApiErrorDetail {
    /// Machine-readable code.
    pub code: ErrorCode,
    /// Human-readable message.
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_ids_round_trip() {
        assert_eq!(parse_event_id("ab12:77"), Some(("ab12".into(), 77)));
        assert_eq!(parse_event_id("77"), None);
        assert_eq!(parse_event_id("ab12:x"), None);
    }

    #[test]
    fn settings_validate() {
        assert!(Settings::default().validate().is_ok());
        let bad = Settings {
            max_concurrent_jobs: 0,
            ..Settings::default()
        };
        assert!(bad.validate().is_err());
    }
}
