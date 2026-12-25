//! Conversions from the daemon's wire types.

use ndm_proto::{AutomationView, Event, EventEnvelope, JobView, PartView, ProgressView};
use ndm_types::{Destination, ErrorClass, JobState, Receipt};

use crate::input::{
    Change, FailClass, Helpers, Input, JobInput, PartInput, ProgressInput, PublisherInput,
    ReceiptInput, StateInput, TogetherInput, TorrentFileInput, TorrentInput, TorrentLiveInput,
};

fn parts(p: &[PartView]) -> Vec<PartInput> {
    p.iter()
        .map(|x| PartInput {
            start: x.start,
            end: x.end,
            done: x.done,
            active: x.active,
            peer: false,
        })
        .collect()
}

fn class(c: ErrorClass) -> FailClass {
    match c {
        ErrorClass::Transient => FailClass::Transient,
        ErrorClass::NeedsInput => FailClass::NeedsInput,
        ErrorClass::Permanent => FailClass::Permanent,
        ErrorClass::Protocol => FailClass::Protocol,
        ErrorClass::Integrity => FailClass::Integrity,
        ErrorClass::Local => FailClass::Local,
    }
}

fn receipt(r: &Receipt) -> ReceiptInput {
    ReceiptInput {
        path: r.path.display().to_string(),
        files: r
            .torrent
            .iter()
            .flat_map(|t| t.files.iter().map(|f| f.index))
            .collect(),
        size: r.size,
        sha256: r.sha256.clone(),
        blake3: r.blake3.clone(),
        verified: r.verified,
        from_cache: r.from_cache,
        finished_at_ms: r.finished_at_ms,
        publisher: r.publisher.as_ref().map(publisher),
    }
}

fn publisher(p: &ndm_types::PublisherCheck) -> PublisherInput {
    use ndm_types::PublisherCheck as P;
    match p {
        P::SiteSigned { domain, .. } | P::Verified { domain, .. } => PublisherInput::SiteSigned {
            domain: domain.clone(),
        },
        P::ChecksumMatch { domain, algo, .. } => PublisherInput::ChecksumMatch {
            domain: domain.clone(),
            algo: algo.clone(),
        },
        P::Mismatch { domain, .. } => PublisherInput::Mismatch {
            domain: domain.clone(),
        },
        P::KeyChanged { domain, new_key_id } => PublisherInput::KeyChanged {
            domain: domain.clone(),
            new_key_id: new_key_id.clone(),
        },
        P::CheckFailed { domain, reason } => PublisherInput::CheckFailed {
            domain: domain.clone(),
            reason: reason.clone(),
        },
        P::Nothing => PublisherInput::Nothing,
    }
}

fn live(t: &ndm_types::torrent::TorrentLive) -> TorrentLiveInput {
    TorrentLiveInput {
        peers: t.peers,
        seeds: t.seeds,
        down_bps: t.down_bps,
        up_bps: t.up_bps,
        file_done: t.file_done.clone(),
        piece_map: t.piece_map.clone(),
        seeding: t.seeding,
    }
}

fn torrent(j: &JobView) -> Option<TorrentInput> {
    if j.torrent.is_none() && j.progress.torrent.is_none() {
        return None;
    }
    let info = j.torrent.as_ref();
    Some(TorrentInput {
        name: info.map(|i| i.name.clone()).unwrap_or_default(),
        info_hash: info.map(|i| i.info_hash.clone()).unwrap_or_default(),
        files: info
            .map(|i| {
                i.files
                    .iter()
                    .map(|f| TorrentFileInput {
                        index: f.index,
                        path: f.path.clone(),
                        size: f.size,
                        selected: f.selected,
                        first: f.first,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        live: j.progress.torrent.as_ref().map(live).unwrap_or_default(),
        limit_down: j.request.policy.max_bytes_per_sec,
        limit_up: j.request.policy.max_up_bytes_per_sec,
    })
}

impl From<&JobView> for JobInput {
    fn from(j: &JobView) -> Self {
        let state = match &j.state {
            JobState::Queued => StateInput::Queued,
            JobState::Resolving => StateInput::Resolving,
            JobState::Transferring => StateInput::Transferring,
            JobState::Verifying => StateInput::Verifying,
            JobState::Materialising => StateInput::Materialising,
            JobState::Done => StateInput::Done,
            JobState::Paused => StateInput::Paused,
            JobState::Waiting(why) => StateInput::Waiting(why.clone()),
            JobState::Failed(e) => StateInput::Failed {
                class: class(e.class),
                message: e.message.clone(),
            },
            JobState::Cancelled => StateInput::Cancelled,
        };
        let url = j.request.source.display();
        let dest_dir = match &j.request.dest {
            Destination::Dir { path } => path.display().to_string(),
            Destination::File { path } => path
                .parent()
                .map_or_else(String::new, |p| p.display().to_string()),
            Destination::CacheOnly => String::new(),
        };
        let filename = j
            .resolved
            .as_ref()
            .map(|r| r.filename.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| j.progress.filename.clone());
        let together = j
            .resolved
            .as_ref()
            .and_then(|r| r.together.as_ref())
            .map(|t| TogetherInput {
                note: t.note.clone(),
                devices: t
                    .devices
                    .iter()
                    .map(|d| (d.name.clone(), d.bytes))
                    .collect(),
                theirs: t.parts.iter().map(|p| (p.start, p.end)).collect(),
            });
        let mut parts = parts(&j.progress.parts);
        if let Some(t) = &together {
            t.mark(&mut parts);
        }
        JobInput {
            key: j.id.to_string(),
            state,
            url,
            dest_dir,
            filename,
            size: j
                .progress
                .total
                .or_else(|| j.resolved.as_ref().and_then(|r| r.size)),
            bytes_done: j.progress.bytes_done,
            speed_bps: j.progress.speed_bps,
            parts,
            expect: j.request.expect.as_ref().map(|d| d.algo.to_string()),
            receipt: j.receipt.as_ref().map(receipt),
            created_at_ms: j.created_at_ms,
            updated_at_ms: j.updated_at_ms,
            torrent: torrent(j),
            play_early: j.request.policy.play_early,
            in_pieces: j.request.source.is_hls(),
            no_parts: !j.request.source.is_torrent()
                && j.resolved.as_ref().is_some_and(|r| !r.accepts_ranges),
            together,
            // A private torrent stays on one device: no choice.
            helpers: (!j.torrent.as_ref().is_some_and(|t| t.private)).then(|| {
                match &j.request.policy.together {
                    None => Helpers::ThisDevice,
                    Some(t) if t.devices.is_none() => Helpers::All,
                    Some(_) => Helpers::Chosen,
                }
            }),
        }
    }
}

impl From<&ProgressView> for ProgressInput {
    fn from(p: &ProgressView) -> Self {
        ProgressInput {
            key: p.job_id.to_string(),
            bytes_done: p.bytes_done,
            size: p.total,
            speed_bps: p.speed_bps,
            filename: p.filename.clone(),
            parts: parts(&p.parts),
            torrent: p.torrent.as_ref().map(live),
        }
    }
}

/// A list snapshot (`GET /jobs`) as an [`Input`].
pub fn snapshot(list: &ndm_proto::JobList) -> Input {
    Input::Snapshot {
        epoch: list.epoch.clone(),
        seq: list.seq,
        jobs: list.jobs.iter().map(JobInput::from).collect(),
    }
}

/// A stream event as an [`Input`]; `None` for events the list does not show (settings).
pub fn event(env: &EventEnvelope) -> Option<Input> {
    let change = match &env.event {
        Event::JobAdded { job } => Change::Added(Box::new(job.into())),
        Event::JobChanged { job } => Change::Changed(Box::new(job.into())),
        Event::JobProgress { progress } => Change::Progress(progress.into()),
        Event::JobRemoved { id } => Change::Removed(id.to_string()),
        Event::SettingsChanged { .. } | Event::AutomationChanged => return None,
    };
    Some(Input::Event {
        epoch: env.epoch.clone(),
        seq: env.seq,
        change,
    })
}

impl From<&AutomationView> for crate::AutomationInput {
    fn from(v: &AutomationView) -> Self {
        crate::AutomationInput {
            windows: v
                .windows
                .iter()
                .map(|w| crate::WindowInput {
                    id: w.id,
                    days: w
                        .window
                        .days
                        .names()
                        .iter()
                        .map(|d| (*d).to_owned())
                        .collect(),
                    start_min: w.window.start_min,
                    end_min: w.window.end_min,
                    cap_bps: w.cap_bps,
                })
                .collect(),
            default_unmetered: v.defaults.unmetered,
            default_on_power: v.defaults.on_power,
            watch: v
                .watch
                .iter()
                .map(|w| crate::WatchInput {
                    id: w.id,
                    path: w.path.clone(),
                    dest: w.dest.clone(),
                })
                .collect(),
            window_open: v.status.window_open,
            window_changes_at_ms: v.status.window_changes_at_ms,
            cap_bps: v.status.cap_bps,
            metered: v.status.metered,
            on_battery: v.status.on_battery,
        }
    }
}
