//! Jobs as an agent sees them: small, flat, and only what it can act on.

use ndm_client::JobView;
use ndm_types::automation::is_automation_wait;
use ndm_types::{JobState, PublisherCheck, WAIT_DISK_SPACE};
use schemars::JsonSchema;
use serde::Serialize;

/// One download.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Job {
    /// Id for the other tools.
    pub job_id: String,
    /// The user's other device it runs on: `path` is on that device, and the other tools need
    /// the same `device`. Absent for downloads on this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// `active`, `done`, `failed`, `paused`, `waiting` or `cancelled`.
    pub state: &'static str,
    /// File name (or address, until the name is known).
    pub name: String,
    /// Where the finished file or folder is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Size in bytes, once known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Bytes so far (unfinished downloads).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_done: Option<u64>,
    /// Bytes per second now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<u64>,
    /// Seconds left at this speed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_seconds: Option<u64>,
    /// SHA-256 of the finished file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// BLAKE3 of the finished file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
    /// True: the file has the checksum that was given or that hf:// / gh:// published.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<bool>,
    /// True: reused from the cache, nothing was downloaded.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub from_cache: bool,
    /// What the file's own site publishes about it; a mismatch means: do not trust the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_check: Option<String>,
    /// The user's other devices that fetched parts of it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub helped_by: Vec<String>,
    /// Why no other device helped, if they were asked to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Why it failed or waits, and what helps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip)]
    address: String,
}

/// Several downloads.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Jobs {
    /// Nothing more will happen by itself: every job is done, failed, paused, cancelled or waiting.
    pub all_finished: bool,
    /// How many are done.
    pub done: usize,
    /// How many failed.
    pub failed: usize,
    /// The downloads.
    pub jobs: Vec<Job>,
}

impl Jobs {
    pub(crate) fn of(views: &[JobView], device: Option<&str>) -> Self {
        let jobs: Vec<Job> = views
            .iter()
            .map(|v| Job {
                device: device.map(Into::into),
                ..Job::of(v)
            })
            .collect();
        let count = |s: &str| jobs.iter().filter(|j| j.state == s).count();
        Self {
            all_finished: count("active") == 0,
            done: count("done"),
            failed: count("failed"),
            jobs,
        }
    }
}

impl Job {
    pub(crate) fn of(v: &JobView) -> Self {
        let p = &v.progress;
        let r = v.receipt.as_ref();
        let (state, error) = match &v.state {
            JobState::Done => ("done", None),
            JobState::Failed(e) => ("failed", Some(e.to_string())),
            JobState::Paused => ("paused", None),
            JobState::Cancelled => ("cancelled", None),
            JobState::Waiting(why) => ("waiting", Some(waiting(why))),
            _ => ("active", None),
        };
        let active = state == "active";
        let size = r
            .map(|r| r.size)
            .or(p.total)
            .or(v.resolved.as_ref().and_then(|r| r.size));
        let address = v.request.source.display();
        let name = r
            .and_then(|r| r.path.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| (!p.filename.is_empty()).then(|| p.filename.clone()))
            .or_else(|| v.resolved.as_ref().map(|r| r.filename.clone()))
            .unwrap_or_else(|| address.clone());
        let together = v.resolved.as_ref().and_then(|r| r.together.as_ref());
        let some = |s: &String| (!s.is_empty()).then(|| s.clone());
        Self {
            job_id: v.id.to_string(),
            device: None,
            state,
            name,
            path: r.map(|r| r.path.display().to_string()),
            size,
            bytes_done: r.is_none().then_some(p.bytes_done),
            speed: (active && p.speed_bps > 0).then_some(p.speed_bps),
            eta_seconds: size
                .filter(|_| active && p.speed_bps > 0)
                .map(|t| t.saturating_sub(p.bytes_done) / p.speed_bps),
            sha256: r.and_then(|r| some(&r.sha256)),
            blake3: r.and_then(|r| some(&r.blake3)),
            verified: r.and_then(|r| r.verified),
            from_cache: r.is_some_and(|r| r.from_cache),
            site_check: r.and_then(|r| r.publisher.as_ref()).and_then(site_check),
            helped_by: together
                .iter()
                .flat_map(|t| &t.devices)
                .filter(|d| !d.this && d.bytes > 0)
                .map(|d| d.name.clone())
                .collect(),
            note: together.and_then(|t| t.note.clone()),
            error,
            address,
        }
    }

    /// Whether the address or the path contains `text` (lower case).
    pub(crate) fn mentions(&self, text: &str) -> bool {
        self.address.to_lowercase().contains(text)
            || self.name.to_lowercase().contains(text)
            || self
                .path
                .as_ref()
                .is_some_and(|p| p.to_lowercase().contains(text))
    }
}

fn waiting(why: &str) -> String {
    if why == WAIT_DISK_SPACE {
        "the disk is full; free some space, then call `resume`".into()
    } else if is_automation_wait(why) {
        format!(
            "waits for a schedule or condition set on this computer ({why}); `resume` starts it now"
        )
    } else {
        format!("waiting: {why}")
    }
}

fn site_check(c: &PublisherCheck) -> Option<String> {
    use PublisherCheck as P;
    Some(match c {
        P::SiteSigned { domain, .. } | P::Verified { domain, .. } => {
            format!("signed by {domain}")
        }
        P::ChecksumMatch { domain, algo, .. } => {
            format!("matches the {algo} published on {domain}")
        }
        P::Mismatch { domain, detail, .. } => {
            format!("MISMATCH with what {domain} publishes: {detail}")
        }
        P::KeyChanged { domain, .. } => {
            format!("{domain} now signs with a different key; ask the user whether to trust it")
        }
        P::CheckFailed { domain, reason } => format!("could not check with {domain}: {reason}"),
        _ => return None,
    })
}
