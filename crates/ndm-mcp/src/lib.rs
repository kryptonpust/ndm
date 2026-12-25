//! `ndm mcp`: a Model Context Protocol server over stdin/stdout.
//!
//! A thin layer over [`ndm_client`]: every call connects to the daemon (starting it when
//! needed), so downloads go on when the agent or this process ends, and a restarted
//! daemon is picked up by the next call. No tool asks a person anything, and none can
//! delete a finished file.
//!
//! It talks to the daemon with the token of an *agent*, not the person's. The daemon
//! enforces that agent's limits (folders, sites, size) and shows it only its own downloads
//! (architecture §6.1).

mod view;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ndm_client::{
    Client, ClientConfig, ClientError, DEFAULT_AGENT, DeviceView, ErrorCode, JobAction, JobView,
};
use ndm_sources::{Config, Resolver, SourceError, Spec};
use ndm_types::automation::is_automation_wait;
use ndm_types::{
    Destination, Digest, HashAlgo, JobId, JobRequest, JobState, Source, Together, TypesError,
};
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;

pub use view::{Job, Jobs};

/// Most files one `download` call starts: every id goes into the agent's context.
const MAX_FILES: usize = 200;
/// Longest a call blocks; many MCP clients give up on a call after a while.
const MAX_WAIT_SECS: u64 = 600;
/// How long `download` waits by default, so small files are done in one call.
const DOWNLOAD_WAIT_SECS: u64 = 20;
const WAIT_SECS: u64 = 50;

/// Why the server ended.
#[derive(Debug, thiserror::Error)]
pub enum McpError {
    /// The configuration in the environment is wrong.
    #[error(transparent)]
    Source(#[from] SourceError),
    /// The conversation with the agent failed.
    #[error("the MCP connection failed: {0}")]
    Transport(String),
}

/// Why a call failed, in words for the agent.
#[derive(Debug, thiserror::Error)]
enum CallError {
    #[error(transparent)]
    Daemon(#[from] ClientError),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    Types(#[from] TypesError),
    #[error("{0}")]
    Usage(String),
}

type Reply<T> = Result<Json<T>, String>;

fn reply<T>(r: Result<T, CallError>) -> Reply<T> {
    r.map(Json).map_err(|e| e.to_string())
}

/// The server.
#[derive(Clone)]
pub struct Server {
    daemon: ClientConfig,
    agent: String,
    /// `daemon` with the agent's token, once it was needed.
    as_agent: Arc<OnceCell<ClientConfig>>,
    sources: Resolver,
}

/// Serve on stdin/stdout as `agent` until the other side closes the connection.
pub async fn serve_stdio(daemon: ClientConfig, agent: String) -> Result<(), McpError> {
    let server = Server {
        daemon,
        agent,
        as_agent: Arc::default(),
        sources: Resolver::new(Config::from_env()?)?,
    };
    let failed = |e: String| McpError::Transport(e);
    let running = server
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| failed(e.to_string()))?;
    running.waiting().await.map_err(|e| failed(e.to_string()))?;
    Ok(())
}

/// Input of `download`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct DownloadInput {
    /// What to download: an http(s) URL, a magnet link, `hf://ORG/NAME[@REVISION][/PATH]`
    /// (Hugging Face; `hf://datasets/...` for datasets) or `gh://OWNER/REPO[@TAG][/ASSET]`
    /// (GitHub release assets, latest release by default).
    pub source: String,
    /// Absolute path of the folder to save into. Created if missing. Existing files are
    /// never overwritten: a taken name becomes `name (1)`, so use the returned `path`.
    /// With `device`: a subfolder of that device's download folder, or an empty string.
    pub directory: String,
    /// Download on this other device of the user (a name from `devices`) instead of here.
    /// The file stays there.
    pub device: Option<String>,
    /// Download here, helped by the user's other devices that you may use (see `devices`),
    /// each over its own internet connection. Worth it for large files. If they cannot help
    /// or would not make it faster, this computer does it alone, and `note` says why.
    pub cooperative: Option<bool>,
    /// With `cooperative`: only these devices may help. Default: all you may use.
    #[serde(default)]
    pub helpers: Vec<String>,
    /// hf:// and gh:// only: keep files matching any of these patterns, e.g. `*.safetensors`.
    #[serde(default)]
    pub include: Vec<String>,
    /// hf:// and gh:// only: leave out files matching any of these patterns.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Expected SHA-256 (hex) of a single file; a mismatch fails the download. Not needed
    /// for hf:// and gh://, where published checksums are used.
    pub sha256: Option<String>,
    /// Videos in pieces (.m3u8, .mpd) only: largest picture height (default 1080).
    pub height: Option<u32>,
    /// Compute checksums and make the file reusable from the cache (default true).
    /// `false` finishes very large files sooner.
    pub checksums: Option<bool>,
    /// Wait up to this many seconds for the result (default 20, at most 600; 0 = return at once).
    pub wait_seconds: Option<u64>,
}

/// Input of `list_files`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListFilesInput {
    /// An `hf://` or `gh://` address.
    pub source: String,
    /// Keep files matching any of these patterns.
    #[serde(default)]
    pub include: Vec<String>,
    /// Leave out files matching any of these patterns.
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// One file of a repository or release.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FileEntry {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    /// The site publishes a checksum, so the download will be verified.
    has_checksum: bool,
}

/// Output of `list_files`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Files {
    /// Commit or release the listing is of.
    revision: String,
    total_files: usize,
    total_bytes: u64,
    /// The first 200 files.
    files: Vec<FileEntry>,
}

/// Jobs to act on.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct JobsInput {
    /// Job ids from `download` or `list`.
    pub job_ids: Vec<String>,
    /// The device they run on, if they were started with one.
    pub device: Option<String>,
}

/// Input of `wait`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct WaitInput {
    /// Job ids from `download` or `list`.
    pub job_ids: Vec<String>,
    /// Give up waiting after this many seconds (default 50, at most 600). The downloads go on.
    pub timeout_seconds: Option<u64>,
    /// The device they run on, if they were started with one.
    pub device: Option<String>,
}

/// Input of `list`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListInput {
    /// Only jobs in this state: `active`, `done`, `failed`, `paused`, `waiting` or `cancelled`.
    pub state: Option<String>,
    /// Only jobs whose address or path contains this text.
    pub search: Option<String>,
    /// At most this many, newest first (default 20, at most 200).
    pub limit: Option<usize>,
    /// Your downloads on this other device of the user instead of those here.
    pub device: Option<String>,
}

/// Input of `verify`.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct VerifyInput {
    /// Absolute path of a file on this computer.
    pub path: String,
    /// SHA-256 or BLAKE3 (hex) it should have, optionally written `blake3:<hex>`.
    pub expected: Option<String>,
}

/// Output of `limits`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Limits {
    /// Folders you may save into, subfolders included. Empty: anywhere.
    folders: Vec<String>,
    /// Sites you may download from; `*.example.org` means its subdomains. Empty: any.
    sites: Vec<String>,
    /// Largest single download in bytes, if limited.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_bytes: Option<u64>,
    /// The user's other devices you may download on (see `devices`). Empty: none.
    devices: Vec<String>,
}

/// Output of `devices`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Devices {
    /// The user's other devices you may use. Empty: none, unless the user allows one with
    /// `ndm agent set --device NAME`.
    devices: Vec<DeviceEntry>,
}

/// One of the user's other devices.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DeviceEntry {
    /// Name for the `device` parameter.
    name: String,
    /// It answered just now.
    online: bool,
    /// It takes downloads from other devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    accepts_downloads: Option<bool>,
    /// Free space in its download folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    free_bytes: Option<u64>,
    /// Largest download it takes.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_bytes: Option<u64>,
    /// `linux`, `windows`, `macos` or `android`.
    #[serde(skip_serializing_if = "Option::is_none")]
    os: Option<String>,
}

/// Output of `verify`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Verified {
    size: u64,
    sha256: String,
    blake3: String,
    /// Whether the file has the expected checksum; absent when none was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    matches: Option<bool>,
}

#[tool_router]
impl Server {
    #[tool(
        description = "Download a file, a video in pieces (.m3u8, .mpd), a Hugging Face model or dataset, GitHub release assets or a torrent. Prefer this over curl, wget or huggingface-cli for anything large: it resumes after interruptions, uses several connections, verifies published checksums, and reuses files it already has. Downloads continue in the background after this returns; if `all_finished` is false, call `wait` with the job ids. Asking again for the same thing returns the same job.",
        annotations(
            title = "Download",
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn download(&self, Parameters(p): Parameters<DownloadInput>) -> Reply<Jobs> {
        reply(self.start(p).await)
    }

    #[tool(
        description = "List the files of an hf:// repository or gh:// release with their sizes, without downloading. Use it to choose `include` patterns or to check the size first.",
        annotations(
            title = "List remote files",
            read_only_hint = true,
            open_world_hint = true
        )
    )]
    async fn list_files(&self, Parameters(p): Parameters<ListFilesInput>) -> Reply<Files> {
        reply(self.remote_files(p).await)
    }

    #[tool(
        description = "Wait until downloads finish (done, failed, paused or cancelled) or the timeout passes, then return their state. A finished download has its `path`, `size` and checksums. If `all_finished` is false, call again.",
        annotations(title = "Wait for downloads", read_only_hint = true)
    )]
    async fn wait(&self, Parameters(p): Parameters<WaitInput>) -> Reply<Jobs> {
        reply(
            async {
                let on = self.device(p.device.as_deref()).await?;
                let ids = self.ids(&p.job_ids, on.as_ref()).await?;
                self.wait_for(&ids, p.timeout_seconds.unwrap_or(WAIT_SECS), on.as_ref())
                    .await
            }
            .await,
        )
    }

    #[tool(
        description = "Progress, speed and result of downloads right now, without waiting.",
        annotations(title = "Download status", read_only_hint = true)
    )]
    async fn status(&self, Parameters(p): Parameters<JobsInput>) -> Reply<Jobs> {
        reply(
            async {
                let on = self.device(p.device.as_deref()).await?;
                let ids = self.ids(&p.job_ids, on.as_ref()).await?;
                self.wait_for(&ids, 0, on.as_ref()).await
            }
            .await,
        )
    }

    #[tool(
        description = "Your recent downloads, newest first, also from earlier sessions.",
        annotations(title = "List downloads", read_only_hint = true)
    )]
    async fn list(&self, Parameters(p): Parameters<ListInput>) -> Reply<Jobs> {
        reply(self.recent(p).await)
    }

    #[tool(
        description = "Pause downloads; what is there so far is kept.",
        annotations(title = "Pause", destructive_hint = false, idempotent_hint = true)
    )]
    async fn pause(&self, Parameters(p): Parameters<JobsInput>) -> Reply<Jobs> {
        reply(self.each(p, JobAction::Pause).await)
    }

    #[tool(
        description = "Continue paused downloads, or try failed ones again.",
        annotations(title = "Resume", destructive_hint = false, idempotent_hint = true)
    )]
    async fn resume(&self, Parameters(p): Parameters<JobsInput>) -> Reply<Jobs> {
        reply(self.each(p, JobAction::Resume).await)
    }

    #[tool(
        description = "Cancel unfinished downloads and discard what was downloaded of them. Finished files are not touched.",
        annotations(title = "Cancel", destructive_hint = true, idempotent_hint = true)
    )]
    async fn cancel(&self, Parameters(p): Parameters<JobsInput>) -> Reply<Jobs> {
        reply(self.each(p, JobAction::Cancel).await)
    }

    #[tool(
        description = "Compute the SHA-256 and BLAKE3 of a local file and compare them with an expected checksum. Finished downloads already list theirs.",
        annotations(title = "Verify a file", read_only_hint = true)
    )]
    async fn verify(&self, Parameters(p): Parameters<VerifyInput>) -> Reply<Verified> {
        reply(
            async {
                let limits = self.client().await?.me().await?.limits.unwrap_or_default();
                may_read(&limits.folders, Path::new(&p.path))?;
                verify_file(p).await
            }
            .await,
        )
    }

    #[tool(
        description = "The user's other devices you may download on (a home server, say), whether they are on, and their free space. Give a name as `device` to `download` to download there instead of on this computer.",
        annotations(title = "Devices", read_only_hint = true)
    )]
    async fn devices(&self) -> Reply<Devices> {
        reply(
            async {
                let all = self.client().await?.devices(true).await?.devices;
                let entry = |d: DeviceView| {
                    let caps = d.capabilities;
                    DeviceEntry {
                        name: d.name,
                        online: d.online,
                        accepts_downloads: caps.as_ref().map(|c| c.accepts_jobs),
                        free_bytes: caps.as_ref().and_then(|c| c.free_bytes),
                        max_bytes: caps.as_ref().and_then(|c| c.max_file_bytes),
                        os: caps.map(|c| c.os),
                    }
                };
                Ok(Devices {
                    devices: all.into_iter().filter(|d| !d.this).map(entry).collect(),
                })
            }
            .await,
        )
    }

    #[tool(
        description = "What the person using this computer allows you: folders, sites and the largest download. Look here when a download is refused, or before choosing a folder.",
        annotations(title = "Limits", read_only_hint = true)
    )]
    async fn limits(&self) -> Reply<Limits> {
        reply(
            async {
                let client = self.client().await?;
                let l = client.me().await?.limits.unwrap_or_default();
                let devices = client.devices(false).await?.devices;
                Ok(Limits {
                    devices: devices.into_iter().map(|d| d.name).collect(),
                    folders: l.folders.iter().map(|f| f.display().to_string()).collect(),
                    sites: l.hosts,
                    max_bytes: l.max_bytes,
                })
            }
            .await,
        )
    }
}

#[tool_handler(
    name = "ndm",
    instructions = "NDM downloads files reliably. Use `download` for files over about 100 MB, for hf:// (Hugging Face) and gh:// (GitHub releases) addresses, and for magnet links; then `wait` until `all_finished` is true and use the returned `path`. A job with state `failed` says why in `error`."
)]
impl ServerHandler for Server {}

impl Server {
    async fn client(&self) -> Result<Client, CallError> {
        let cfg = self
            .as_agent
            .get_or_try_init(|| {
                self.daemon
                    .as_agent(&self.agent, self.agent == DEFAULT_AGENT)
            })
            .await?;
        Ok(Client::connect(cfg.clone()).await?)
    }

    /// The device a call names, if it names one. The daemon shows an agent only those it may use.
    async fn device(&self, name: Option<&str>) -> Result<Option<DeviceView>, CallError> {
        let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
            return Ok(None);
        };
        let client = self.client().await?;
        let known = client.devices(false).await?.devices;
        if known.is_empty() {
            return Err(CallError::Usage(format!(
                "you may not use the device {name:?}, or any other. Ask the user: only they may allow it, with `ndm agent set --device NAME`"
            )));
        }
        Ok(Some(client.find_device(name).await?))
    }

    async fn ids(
        &self,
        given: &[String],
        on: Option<&DeviceView>,
    ) -> Result<Vec<JobId>, CallError> {
        if given.is_empty() {
            return Err(CallError::Usage("give at least one job id".into()));
        }
        let mut ids = Vec::new();
        for g in given {
            let g = g.trim();
            let id = match g.parse::<JobId>() {
                Ok(id) => id,
                Err(_) => {
                    let client = self.client().await?;
                    match on {
                        Some(d) => client.find_device_job(&d.id, g).await?.id,
                        None => client.find_job(g).await?.id,
                    }
                }
            };
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    /// The requests a `download` call stands for.
    async fn requests(&self, p: &DownloadInput) -> Result<Vec<JobRequest>, CallError> {
        let dir = PathBuf::from(&p.directory);
        let elsewhere = p.device.as_deref().is_some_and(|d| !d.trim().is_empty());
        if dir.is_absolute() == elsewhere {
            return Err(CallError::Usage(if elsewhere {
                format!(
                    "with `device`, `directory` is a subfolder of that device's download folder (or empty), not {:?}",
                    p.directory
                )
            } else {
                format!(
                    "`directory` must be an absolute path, not {:?}",
                    p.directory
                )
            }));
        }
        let source = p.source.trim();
        let in_pieces = ndm_view::video::is_playlist(source);
        if p.height.is_some() && !in_pieces {
            return Err(CallError::Usage(
                "`height` is for videos in pieces (.m3u8 and .mpd addresses)".into(),
            ));
        }
        let mut reqs = if let Some(spec) = Spec::parse(source) {
            let mut listing = self.sources.list(&spec?).await?;
            listing.filter(&p.include, &p.exclude);
            match listing.files.len() {
                0 => {
                    return Err(CallError::Usage(
                        "no file matches `include` / `exclude`; `list_files` shows what is there"
                            .into(),
                    ));
                }
                n if n > MAX_FILES => {
                    return Err(CallError::Usage(format!(
                        "{n} files, and one call starts at most {MAX_FILES}; narrow it with `include`, `exclude` or a path"
                    )));
                }
                _ => {}
            }
            listing
                .files
                .iter()
                .map(|f| f.request(&dir))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            if !p.include.is_empty() || !p.exclude.is_empty() {
                return Err(CallError::Usage(
                    "`include` and `exclude` are for hf:// and gh:// addresses".into(),
                ));
            }
            let source = if source.to_ascii_lowercase().starts_with("magnet:") {
                Source::magnet(source)?
            } else if in_pieces {
                let height = p.height.unwrap_or(ndm_view::video::USUAL_HEIGHT);
                Source::hls(source, Some(height))?
            } else {
                Source::http(source)?
            };
            vec![JobRequest::to_dir(source, dir)]
        };
        if let Some(h) = &p.sha256 {
            match reqs.as_mut_slice() {
                [one] => one.expect = Some(Digest::new(HashAlgo::Sha256, h)?),
                many => {
                    return Err(CallError::Usage(format!(
                        "`sha256` describes one file; this address has {}",
                        many.len()
                    )));
                }
            }
        }
        let together = p.cooperative.unwrap_or(!p.helpers.is_empty());
        if together && elsewhere {
            return Err(CallError::Usage(
                "`cooperative` is for downloads on this computer; leave out `device`".into(),
            ));
        }
        for r in &mut reqs {
            r.policy.hash = Some(p.checksums.unwrap_or(true));
            r.policy.together = together.then(|| Together {
                devices: (!p.helpers.is_empty()).then(|| p.helpers.clone()),
            });
        }
        Ok(reqs)
    }

    async fn start(&self, p: DownloadInput) -> Result<Jobs, CallError> {
        let on = self.device(p.device.as_deref()).await?;
        let reqs = self.requests(&p).await?;
        let client = self.client().await?;
        let mut ids = Vec::new();
        for r in &reqs {
            let sent = match &on {
                Some(d) => client.submit_to(&d.id, r, false).await,
                None => client.submit(r, false).await,
            };
            let job = match sent {
                Ok(s) => s.job,
                Err(e) if ids.is_empty() => return Err(refusal(e, r, &p.directory)),
                Err(e) => {
                    return Err(CallError::Usage(format!(
                        "{} of {} downloads were started, then: {e}",
                        ids.len(),
                        reqs.len()
                    )));
                }
            };
            // The same thing was asked for before and stopped half-way.
            let stopped = match &job.state {
                JobState::Paused => true,
                JobState::Waiting(why) => !is_automation_wait(why),
                _ => false,
            };
            if stopped
                && let Err(e) = control(&client, on.as_ref(), job.id, JobAction::Resume).await
            {
                // A person paused their own download: it stays paused.
                if e.code() != Some(ErrorCode::Forbidden) {
                    return Err(e.into());
                }
            }
            ids.push(job.id);
        }
        let secs = p.wait_seconds.unwrap_or(DOWNLOAD_WAIT_SECS);
        self.wait_for(&ids, secs, on.as_ref()).await
    }

    /// The jobs once all have settled, or as they are after `secs`.
    async fn wait_for(
        &self,
        ids: &[JobId],
        secs: u64,
        on: Option<&DeviceView>,
    ) -> Result<Jobs, CallError> {
        let until = tokio::time::Instant::now() + Duration::from_secs(secs.min(MAX_WAIT_SECS));
        let mut client = self.client().await?;
        let mut pause = Duration::from_millis(100);
        loop {
            match self.look(&client, ids, on).await {
                Ok(jobs) => {
                    if jobs.all_finished || tokio::time::Instant::now() >= until {
                        return Ok(jobs);
                    }
                }
                // The daemon was restarted (an update, say), or the other device cannot be
                // reached for a moment: the jobs are still there.
                Err(CallError::Daemon(e))
                    if may_pass(&e) && tokio::time::Instant::now() < until =>
                {
                    client = self.client().await?;
                }
                Err(e) => return Err(e),
            }
            tokio::time::sleep_until((tokio::time::Instant::now() + pause).min(until)).await;
            pause = (pause * 2).min(Duration::from_secs(1));
        }
    }

    async fn look(
        &self,
        client: &Client,
        ids: &[JobId],
        on: Option<&DeviceView>,
    ) -> Result<Jobs, CallError> {
        let mut views = Vec::with_capacity(ids.len());
        if let [one] = ids {
            views.push(match on {
                Some(d) => client.device_job(&d.id, *one).await?,
                None => client.get_job(*one).await?,
            });
        } else {
            let wanted: HashSet<_> = ids.iter().collect();
            let all = jobs_on(client, on).await?;
            let mut found: Vec<JobView> =
                all.into_iter().filter(|j| wanted.contains(&j.id)).collect();
            for id in ids {
                let i = found
                    .iter()
                    .position(|j| j.id == *id)
                    .ok_or_else(|| CallError::Usage(format!("there is no job {id}")))?;
                views.push(found.swap_remove(i));
            }
        }
        Ok(Jobs::of(&views, on.map(|d| d.name.as_str())))
    }

    async fn each(&self, p: JobsInput, action: JobAction) -> Result<Jobs, CallError> {
        let on = self.device(p.device.as_deref()).await?;
        let ids = self.ids(&p.job_ids, on.as_ref()).await?;
        let client = self.client().await?;
        let mut views = Vec::new();
        for id in ids {
            views.push(control(&client, on.as_ref(), id, action).await?);
        }
        Ok(Jobs::of(&views, on.as_ref().map(|d| d.name.as_str())))
    }

    async fn recent(&self, p: ListInput) -> Result<Jobs, CallError> {
        let known = ["active", "done", "failed", "paused", "waiting", "cancelled"];
        if let Some(s) = p.state.as_deref().filter(|s| !known.contains(s)) {
            return Err(CallError::Usage(format!(
                "unknown state {s:?}; use one of {}",
                known.join(", ")
            )));
        }
        let search = p.search.map(|s| s.to_lowercase());
        let on = self.device(p.device.as_deref()).await?;
        let mut views = jobs_on(&self.client().await?, on.as_ref()).await?;
        views.retain(|j| {
            let job = Job::of(j);
            p.state.as_deref().is_none_or(|s| job.state == s)
                && search.as_deref().is_none_or(|s| job.mentions(s))
        });
        views.truncate(p.limit.unwrap_or(20).min(MAX_FILES));
        Ok(Jobs::of(&views, on.as_ref().map(|d| d.name.as_str())))
    }

    async fn remote_files(&self, p: ListFilesInput) -> Result<Files, CallError> {
        let spec = Spec::parse(&p.source).ok_or_else(|| {
            CallError::Usage("only hf:// and gh:// addresses can be listed".into())
        })??;
        let mut l = self.sources.list(&spec).await?;
        l.filter(&p.include, &p.exclude);
        Ok(Files {
            revision: l.revision,
            total_files: l.files.len(),
            total_bytes: l.files.iter().filter_map(|f| f.size).sum(),
            files: l
                .files
                .into_iter()
                .take(MAX_FILES)
                .map(|f| FileEntry {
                    path: f.path,
                    size: f.size,
                    has_checksum: f.sha256.is_some() || f.git_id.is_some(),
                })
                .collect(),
        })
    }
}

async fn jobs_on(client: &Client, on: Option<&DeviceView>) -> Result<Vec<JobView>, ClientError> {
    Ok(match on {
        Some(d) => client.device_jobs(&d.id).await?.jobs,
        None => client.list_jobs().await?.jobs,
    })
}

async fn control(
    client: &Client,
    on: Option<&DeviceView>,
    id: JobId,
    action: JobAction,
) -> Result<JobView, ClientError> {
    match (on, action) {
        (Some(d), _) => client.control_on(&d.id, id, action).await,
        (None, JobAction::Pause) => client.pause(id).await,
        (None, JobAction::Resume) => client.resume(id).await,
        (None, JobAction::Cancel) => client.cancel(id).await,
    }
}

/// Whether asking again in a moment may help.
fn may_pass(e: &ClientError) -> bool {
    match e {
        // 503: the other device cannot be reached.
        ClientError::Api { status, code, .. } => *status == 503 || code.is_none(),
        _ => true,
    }
}

/// The daemon refuses the folder of one file, which for a repository may be a subfolder.
/// What the user has to allow is the folder that was asked for.
fn refusal(e: ClientError, req: &JobRequest, asked: &str) -> CallError {
    let Destination::Dir { path } = &req.dest else {
        return e.into();
    };
    let asked = asked.trim_end_matches('/');
    if e.code() != Some(ErrorCode::Forbidden) || !path.starts_with(asked) || asked.is_empty() {
        return e.into();
    }
    CallError::Usage(e.to_string().replace(&path.display().to_string(), asked))
}

/// With a folder limit, only files in those folders may be read.
fn may_read(folders: &[PathBuf], path: &Path) -> Result<(), CallError> {
    let inside = || {
        let real = std::fs::canonicalize(path).ok()?;
        folders
            .iter()
            .filter_map(|f| std::fs::canonicalize(f).ok())
            .any(|f| real.starts_with(f))
            .then_some(())
    };
    if folders.is_empty() || inside().is_some() {
        return Ok(());
    }
    Err(CallError::Usage(format!(
        "{} is not a file in a folder you may use; `limits` lists them",
        path.display()
    )))
}

async fn verify_file(p: VerifyInput) -> Result<Verified, CallError> {
    let path = PathBuf::from(&p.path);
    if !path.is_absolute() {
        return Err(CallError::Usage("`path` must be an absolute path".into()));
    }
    let expected = p.expected.map(|e| e.trim().to_ascii_lowercase());
    let hex_of = |e: &str| {
        let h = e.split_once(':').map_or(e, |(_, h)| h);
        h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())
    };
    if expected.as_deref().is_some_and(|e| !hex_of(e)) {
        return Err(CallError::Usage(
            "`expected` must be 64 hex digits (SHA-256 or BLAKE3)".into(),
        ));
    }
    let shown = p.path;
    let hashed = tokio::task::spawn_blocking(move || -> std::io::Result<(u64, String, String)> {
        use sha2::Digest as _;
        use std::io::Read as _;
        let mut f = std::fs::File::open(path)?;
        let (mut sha, mut b3) = (sha2::Sha256::new(), blake3::Hasher::new());
        let (mut buf, mut size) = (vec![0u8; 1 << 20], 0);
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            sha.update(&buf[..n]);
            b3.update(&buf[..n]);
            size += n as u64;
        }
        Ok((
            size,
            hex::encode(sha.finalize()),
            b3.finalize().to_hex().to_string(),
        ))
    })
    .await;
    let (size, sha256, blake3) = match hashed {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => return Err(CallError::Usage(format!("{shown}: {e}"))),
        Err(e) => return Err(CallError::Usage(e.to_string())),
    };
    let matches = expected.map(|e| match e.split_once(':') {
        Some(("sha256", h)) => h == sha256,
        Some(("blake3", h)) => h == blake3,
        Some(_) => false,
        None => e == sha256 || e == blake3,
    });
    Ok(Verified {
        size,
        sha256,
        blake3,
        matches,
    })
}
