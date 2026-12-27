//! Typed async client for the NDM daemon (architecture §2, §5.1).
//!
//! ```no_run
//! # async fn demo() -> Result<(), ndm_client::ClientError> {
//! use ndm_client::{Client, ClientConfig};
//! let paths = ndm_client::Paths::resolve(None).expect("a home directory");
//! let client = Client::connect(ClientConfig::new(&paths)).await?;
//! let list = client.list_jobs().await?;
//! // Snapshot first, then the stream from the snapshot's cursor: no gap.
//! let mut events = client.events(Some((list.epoch.clone(), list.seq)));
//! # Ok(()) }
//! ```
//!
//! - [`Client::connect`] checks the API version, and starts the daemon first
//!   if [`ClientConfig::autostart`] says so;
//! - every call opens a short connection to the local socket/pipe (cheap
//!   there) and sends `Authorization: Bearer <token>`;
//! - [`EventStream`] reconnects by itself and resumes from the last event seen.

mod agents;
mod automation;
mod autostart;
mod devices;
mod error;
mod events;
mod http;
mod sse;

pub use agents::{DEFAULT_AGENT, set_agent_removed};
pub use autostart::{AutoStart, start_apart};
pub use error::ClientError;
pub use events::{EventStream, StreamItem};
pub use ndm_proto::devices::*;
pub use ndm_proto::wire::*;
pub use ndm_proto::{AutomationStatus, AutomationView};
pub use ndm_proto::{Paths, wire};

use std::path::PathBuf;
use std::sync::Arc;

use ndm_types::{ClientScope, JobId, JobRequest};

/// How to reach the daemon.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Unix socket path / Windows pipe name.
    pub endpoint: PathBuf,
    /// File with the bearer token (read when connecting, after any auto-start,
    /// because the daemon creates it on its first run).
    pub token_file: PathBuf,
    /// Use this token instead of reading the file.
    pub token: Option<String>,
    /// Start the daemon when it is not running.
    pub autostart: Option<AutoStart>,
}

impl ClientConfig {
    /// Connect to the daemon of `paths` using its bootstrap token; no auto-start.
    pub fn new(paths: &Paths) -> Self {
        Self {
            endpoint: paths.endpoint.clone(),
            token_file: paths.token_file.clone(),
            token: None,
            autostart: None,
        }
    }

    /// Start `exe args...` (which must run the daemon) when nothing answers.
    #[must_use]
    pub fn with_autostart(mut self, autostart: AutoStart) -> Self {
        self.autostart = Some(autostart);
        self
    }

    /// Authenticate with `token` instead of the token file.
    #[must_use]
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.token = Some(token.into());
        self
    }
}

struct Inner {
    endpoint: PathBuf,
    token: String,
    version: VersionInfo,
}

/// A connected, version-checked client. Cheap to clone.
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("endpoint", &self.inner.endpoint)
            .field("daemon", &self.inner.version)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Connect, starting the daemon if configured, and check the API version.
    pub async fn connect(cfg: ClientConfig) -> Result<Self, ClientError> {
        let version = match http::fetch_version(&cfg.endpoint).await {
            Ok(v) => v,
            Err(e) if e.is_not_running() => match &cfg.autostart {
                Some(auto) => autostart::start_and_wait(auto, &cfg.endpoint).await?,
                None => return Err(ClientError::NotRunning(cfg.endpoint.clone())),
            },
            Err(e) => return Err(e),
        };
        check_version(&version)?;
        let token = match &cfg.token {
            Some(t) => t.clone(),
            None => ndm_proto::paths::read_token_file(&cfg.token_file).map_err(|e| {
                ClientError::Token(format!(
                    "cannot read the token file {}: {e}",
                    cfg.token_file.display()
                ))
            })?,
        };
        Ok(Self {
            inner: Arc::new(Inner {
                endpoint: cfg.endpoint,
                token,
                version,
            }),
        })
    }

    /// Like [`Client::connect`], but a daemon that speaks an *older* API (it survived an
    /// update of the app) is asked to exit and a matching one is started in its place
    /// (needs [`ClientConfig::autostart`]). A daemon with a *newer* API than this client is
    /// never touched: the old app cannot drive it, and says so.
    pub async fn connect_upgrading(cfg: ClientConfig) -> Result<Self, ClientError> {
        match Self::connect(cfg.clone()).await {
            Err(ClientError::VersionMismatch { daemon_api, .. })
                if daemon_api < API_VERSION && cfg.autostart.is_some() =>
            {
                let version = http::fetch_version(&cfg.endpoint).await?;
                let token = match &cfg.token {
                    Some(t) => t.clone(),
                    None => ndm_proto::paths::read_token_file(&cfg.token_file)
                        .map_err(|e| ClientError::Token(e.to_string()))?,
                };
                let old = Self {
                    inner: Arc::new(Inner {
                        endpoint: cfg.endpoint.clone(),
                        token,
                        version,
                    }),
                };
                old.shutdown_and_wait().await?;
                Self::connect(cfg).await
            }
            other => other,
        }
    }

    /// [`Client::shutdown`], then wait (up to 15 s) until nothing answers on the socket,
    /// so a new daemon can take its place.
    pub async fn shutdown_and_wait(&self) -> Result<(), ClientError> {
        self.shutdown().await?;
        for _ in 0..300 {
            match http::fetch_version(self.endpoint()).await {
                Err(e) if e.is_not_running() => return Ok(()),
                _ => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
            }
        }
        Err(ClientError::Other(
            "the old daemon did not exit within 15 seconds".into(),
        ))
    }

    /// What the daemon reported when we connected.
    pub fn daemon_version(&self) -> &VersionInfo {
        &self.inner.version
    }

    pub(crate) fn endpoint(&self) -> &std::path::Path {
        &self.inner.endpoint
    }

    pub(crate) fn token(&self) -> &str {
        &self.inner.token
    }

    /// `GET /version` again (e.g. to notice a restarted daemon).
    pub async fn version(&self) -> Result<VersionInfo, ClientError> {
        http::fetch_version(self.endpoint()).await
    }

    /// All jobs plus the event cursor they correspond to.
    pub async fn list_jobs(&self) -> Result<JobList, ClientError> {
        http::call(self, "GET", "/jobs", None::<&()>).await
    }

    /// One job.
    pub async fn get_job(&self, id: JobId) -> Result<JobView, ClientError> {
        http::call(self, "GET", &format!("/jobs/{id}"), None::<&()>).await
    }

    /// Submit a download (idempotent, see [`SubmitRequest`]).
    pub async fn submit(
        &self,
        request: &JobRequest,
        force: bool,
    ) -> Result<SubmitResponse, ClientError> {
        let body = SubmitRequest {
            request: request.clone(),
            force,
            automation: None,
        };
        http::call(self, "POST", "/jobs", Some(&body)).await
    }

    /// Pause a job.
    pub async fn pause(&self, id: JobId) -> Result<JobView, ClientError> {
        http::call(self, "POST", &format!("/jobs/{id}/pause"), None::<&()>).await
    }

    /// Queue a paused, waiting, failed or cancelled job again.
    pub async fn resume(&self, id: JobId) -> Result<JobView, ClientError> {
        http::call(self, "POST", &format!("/jobs/{id}/resume"), None::<&()>).await
    }

    /// Check a finished download against what its site publishes again (the site's
    /// signed manifest and a checksum file beside it); the answer is the job with the
    /// new `receipt.publisher`. Fails with a conflict when checking is not available
    /// (switched off in the settings, or not a download from an https site).
    pub async fn verify(&self, id: JobId) -> Result<JobView, ClientError> {
        http::call(self, "POST", &format!("/jobs/{id}/verify"), None::<&()>).await
    }

    /// [`Client::verify`], and trust `new_key_id` (what a `key_changed` result named) as
    /// the site's key from now on.
    pub async fn verify_trusting(
        &self,
        id: JobId,
        new_key_id: &str,
    ) -> Result<JobView, ClientError> {
        // A key id is `k1-` and hex; anything else is encoded so it cannot add parameters.
        let key: String = new_key_id
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    char::from(b).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        http::call(
            self,
            "POST",
            &format!("/jobs/{id}/verify?trust_new_key={key}"),
            None::<&()>,
        )
        .await
    }

    /// Cancel a job.
    pub async fn cancel(&self, id: JobId) -> Result<JobView, ClientError> {
        http::call(self, "POST", &format!("/jobs/{id}/cancel"), None::<&()>).await
    }

    /// Forget a job (a finished download's file is kept; a partial file is removed).
    pub async fn delete(&self, id: JobId) -> Result<DeleteOutcome, ClientError> {
        self.delete_with(id, DeleteMode::ListOnly).await
    }

    /// Forget a job and handle its file as `mode` says (list only, trash, delete for good).
    pub async fn delete_with(
        &self,
        id: JobId,
        mode: DeleteMode,
    ) -> Result<DeleteOutcome, ClientError> {
        http::call(
            self,
            "DELETE",
            &format!("/jobs/{id}?mode={}", mode.as_str()),
            None::<&()>,
        )
        .await
    }

    /// Undo a recent trash delete of a finished download (file and list entry come back).
    pub async fn restore(&self, id: JobId) -> Result<JobView, ClientError> {
        http::call(self, "POST", &format!("/jobs/{id}/restore"), None::<&()>).await
    }

    /// Choose which files of a torrent job are downloaded (indices from the
    /// job's `torrent` info) and, with `first`, which of them come before the rest. The
    /// job keeps running; a finished one starts again for the files it does not have.
    pub async fn select_files(
        &self,
        id: JobId,
        files: &[u32],
        first: Option<&[u32]>,
    ) -> Result<JobView, ClientError> {
        let body = ndm_proto::SelectFiles {
            files: files.to_vec(),
            first: first.map(<[u32]>::to_vec),
        };
        http::call(self, "PUT", &format!("/jobs/{id}/files"), Some(&body)).await
    }

    /// Fetch a video or audio file from the front, or no longer.
    pub async fn set_play_early(&self, id: JobId, on: bool) -> Result<JobView, ClientError> {
        let body = PlayEarly { on };
        http::call(self, "PUT", &format!("/jobs/{id}/play-early"), Some(&body)).await
    }

    /// Let other devices help with a download that has begun (`Some`), or no longer.
    pub async fn set_helpers(
        &self,
        id: JobId,
        together: Option<ndm_types::Together>,
    ) -> Result<JobView, ClientError> {
        let body = ndm_proto::SetHelpers { together };
        http::call(self, "PUT", &format!("/jobs/{id}/helpers"), Some(&body)).await
    }

    /// A link a media player can open, also while the file is still being downloaded.
    pub async fn play(&self, id: JobId, file: Option<u32>) -> Result<PlayLink, ClientError> {
        let body = PlayRequest { file };
        http::call(self, "POST", &format!("/jobs/{id}/play"), Some(&body)).await
    }

    /// Set the job's own speed caps in bytes per second (`None` = no cap; both
    /// are replaced). A running job follows at once.
    pub async fn set_limits(
        &self,
        id: JobId,
        down: Option<u64>,
        up: Option<u64>,
    ) -> Result<JobView, ClientError> {
        let body = ndm_proto::SetLimits {
            down_bytes_per_sec: down,
            up_bytes_per_sec: up,
        };
        http::call(self, "PUT", &format!("/jobs/{id}/limits"), Some(&body)).await
    }

    /// A torrent's file list, without starting a download. A magnet link needs
    /// the swarm for this and can take a couple of minutes.
    pub async fn inspect_torrent(
        &self,
        source: &ndm_types::Source,
    ) -> Result<ndm_types::torrent::TorrentInfo, ClientError> {
        let body = ndm_proto::InspectRequest {
            source: source.clone(),
        };
        http::call(self, "POST", "/torrents/inspect", Some(&body)).await
    }

    /// What a video in pieces offers, without downloading it.
    pub async fn inspect_video(
        &self,
        body: &ndm_proto::InspectVideoRequest,
    ) -> Result<ndm_types::HlsInfo, ClientError> {
        http::call(self, "POST", "/videos/inspect", Some(body)).await
    }

    /// Current settings.
    pub async fn settings(&self) -> Result<Settings, ClientError> {
        http::call(self, "GET", "/settings", None::<&()>).await
    }

    /// Replace the settings.
    pub async fn set_settings(&self, settings: &Settings) -> Result<Settings, ClientError> {
        http::call(self, "PUT", "/settings", Some(settings)).await
    }

    /// Ask the daemon to exit (jobs are checkpointed and resume at the next start).
    pub async fn shutdown(&self) -> Result<(), ClientError> {
        http::call_empty(self, "POST", "/shutdown").await
    }

    /// Mint a token for another client (UI-scope tokens only).
    pub async fn create_token(
        &self,
        name: &str,
        scope: ClientScope,
    ) -> Result<CreatedToken, ClientError> {
        let body = CreateToken {
            name: name.to_owned(),
            scope,
            limits: None,
        };
        http::call(self, "POST", "/tokens", Some(&body)).await
    }

    /// Active client tokens (UI-scope tokens only).
    pub async fn list_tokens(&self) -> Result<Vec<TokenInfo>, ClientError> {
        http::call(self, "GET", "/tokens", None::<&()>).await
    }

    /// Revoke a client token (UI-scope tokens only).
    pub async fn revoke_token(&self, id: &str) -> Result<(), ClientError> {
        http::call_empty(self, "DELETE", &format!("/tokens/{id}")).await
    }

    /// The event stream. `from` is `(epoch, seq)` of the last event already
    /// applied (take it from [`JobList`]); `None` starts at "now". The stream
    /// reconnects on its own and resumes from the last event it delivered.
    pub fn events(&self, from: Option<(String, u64)>) -> EventStream {
        EventStream::new(self.clone(), from)
    }

    /// Resolve a job id or unique id prefix.
    pub async fn find_job(&self, id_or_prefix: &str) -> Result<JobView, ClientError> {
        if let Ok(id) = id_or_prefix.parse::<JobId>() {
            return self.get_job(id).await;
        }
        by_prefix(self.list_jobs().await?.jobs, id_or_prefix)
    }
}

fn by_prefix(jobs: Vec<JobView>, prefix: &str) -> Result<JobView, ClientError> {
    let mut hits: Vec<JobView> = jobs
        .into_iter()
        .filter(|j| j.id.to_string().starts_with(prefix))
        .collect();
    match hits.len() {
        0 => Err(ClientError::Other(format!("no job matches {prefix:?}"))),
        1 => Ok(hits.remove(0)),
        n => Err(ClientError::Other(format!(
            "{prefix:?} is ambiguous ({n} jobs match)"
        ))),
    }
}

/// Refuse a daemon that speaks another API version.
fn check_version(v: &VersionInfo) -> Result<(), ClientError> {
    if v.api_version == API_VERSION {
        return Ok(());
    }
    Err(ClientError::VersionMismatch {
        daemon_api: v.api_version,
        daemon_build: v.daemon_version.clone(),
        client_api: API_VERSION,
        client_build: env!("CARGO_PKG_VERSION").to_owned(),
    })
}
