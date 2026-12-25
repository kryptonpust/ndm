//! The job service as the download manager behind NDM Mesh: what a paired device's request
//! turns into. Who may ask for what was decided in `ndm-mesh` before it gets here.

use std::path::PathBuf;

use async_trait::async_trait;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use ndm_mesh::{EventFrame, FinishedFile, Host, Refusal, RefusalCode};
use ndm_proto::{Capabilities, Event, JobAction, JobList, JobView, SubmitResponse};
use ndm_types::{JobId, JobRequest, JobState};

use super::{JobService, ServiceError};

/// Most downloads in one list for another device, newest first.
const MAX_LISTED: usize = 500;

impl From<ServiceError> for Refusal {
    fn from(e: ServiceError) -> Self {
        let code = match &e {
            ServiceError::NotFound(_) => RefusalCode::NotFound,
            ServiceError::Conflict(_) => RefusalCode::Conflict,
            ServiceError::BadRequest(_) => RefusalCode::BadRequest,
            ServiceError::Internal(_) => RefusalCode::Internal,
        };
        Refusal::new(code, e.to_string())
    }
}

/// Settings and the like are this device's own business.
fn is_about_a_job(e: &Event) -> bool {
    matches!(
        e,
        Event::JobAdded { .. }
            | Event::JobChanged { .. }
            | Event::JobProgress { .. }
            | Event::JobRemoved { .. }
    )
}

#[async_trait]
impl Host for JobService {
    async fn capabilities(&self) -> Capabilities {
        let status = self.automation().map(|a| a.status).unwrap_or_default();
        let unfinished = self.store().list_jobs().map_or(0, |jobs| {
            jobs.iter().filter(|j| !j.state.is_terminal()).count()
        });
        Capabilities {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            os: std::env::consts::OS.to_owned(),
            unfinished_jobs: u32::try_from(unfinished).unwrap_or(u32::MAX),
            metered: status.metered,
            on_battery: status.on_battery,
            battery_percent: status.battery_percent,
            ..Capabilities::default()
        }
    }

    fn download_folder(&self) -> Option<PathBuf> {
        if let Some(d) = self.settings().default_download_dir {
            return Some(PathBuf::from(d)).filter(|d| d.is_absolute());
        }
        let dirs = directories::UserDirs::new()?;
        Some(
            dirs.download_dir()
                .map_or_else(|| dirs.home_dir().join("Downloads"), Into::into),
        )
    }

    async fn submit(&self, request: JobRequest, force: bool) -> Result<SubmitResponse, Refusal> {
        Ok(JobService::submit(self, request, force).await?)
    }

    async fn jobs(&self) -> Result<JobList, Refusal> {
        let svc = self.clone();
        let (seq, mut jobs) = tokio::task::spawn_blocking(move || svc.list())
            .await
            .map_err(|e| ServiceError::Internal(e.to_string()))??;
        jobs.truncate(MAX_LISTED);
        Ok(JobList {
            epoch: self.bus().epoch().to_owned(),
            seq,
            jobs,
        })
    }

    async fn job(&self, id: JobId) -> Result<JobView, Refusal> {
        Ok(self.get(id)?)
    }

    async fn control(&self, id: JobId, action: JobAction) -> Result<JobView, Refusal> {
        Ok(match action {
            JobAction::Pause => self.pause(id).await?,
            JobAction::Resume => self.resume(id)?,
            JobAction::Cancel => self.cancel(id).await?,
        })
    }

    fn events(&self, since: Option<(String, u64)>) -> BoxStream<'static, EventFrame> {
        let sub = self.bus().subscribe(since);
        let epoch = self.bus().epoch().to_owned();
        async_stream::stream! {
            yield EventFrame::Start { epoch, seq: sub.seq };
            if let Some(reason) = sub.resync {
                yield EventFrame::Resync { reason };
            }
            let mut sent = 0;
            for env in sub.backlog {
                sent = env.seq;
                if is_about_a_job(&env.event) {
                    yield EventFrame::Event { event: Box::new((*env).clone()) };
                }
            }
            let mut live = sub.live;
            // Too slow, or the daemon stops: the stream ends, and the other side asks again
            // from the last event it saw.
            while let Ok(env) = live.recv().await {
                if env.seq > sent {
                    sent = env.seq;
                    if is_about_a_job(&env.event) {
                        yield EventFrame::Event { event: Box::new((*env).clone()) };
                    }
                }
            }
        }
        .boxed()
    }

    async fn finished_file(&self, id: JobId) -> Result<FinishedFile, Refusal> {
        let job = self.store().get_job(id).map_err(ServiceError::from)?;
        let receipt = self.store().get_receipt(id).map_err(ServiceError::from)?;
        let Some(r) = receipt.filter(|_| job.state == JobState::Done) else {
            return Err(Refusal::new(
                RefusalCode::Conflict,
                format!("that download is {}, not finished", job.state.tag()),
            ));
        };
        if r.torrent.as_ref().is_some_and(|t| t.files.len() != 1) {
            return Err(Refusal::new(
                RefusalCode::Conflict,
                "that torrent has several files; only single files can be copied so far",
            ));
        }
        Ok(FinishedFile {
            path: r.path,
            size: r.size,
            blake3: (!r.blake3.is_empty()).then_some(r.blake3),
            finished_at_ms: r.finished_at_ms,
        })
    }
}
