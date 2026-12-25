//! What the model is fed with: plain records that mirror what a UI needs to
//! know about a job. The daemon's wire types convert into these (feature
//! `wire`); an in-process engine can build them directly.

/// `StateInput::Waiting` reason: the disk is full (same code as the engine's `WAIT_DISK_SPACE`).
pub const WAIT_DISK_SPACE: &str = "disk_space";

/// `StateInput::Waiting` reason: the same torrent runs in another job (same code as the engine's `WAIT_TORRENT_ACTIVE`).
pub const WAIT_TORRENT_ACTIVE: &str = "torrent_active";

/// `StateInput::Waiting` reason: the network is metered (`ndm_types::WAIT_UNMETERED`).
pub const WAIT_UNMETERED: &str = "unmetered_network";

/// `StateInput::Waiting` reason: the computer is on battery (`ndm_types::WAIT_POWER`).
pub const WAIT_POWER: &str = "power";

/// `StateInput::Waiting` reason prefix: `start_at:<unix ms>` (`ndm_types::WAIT_START_AT`).
pub const WAIT_START_AT: &str = "start_at";

/// `StateInput::Waiting` reason prefix: `window:<unix ms>` (`ndm_types::WAIT_WINDOW`).
pub const WAIT_WINDOW: &str = "window";

/// The time in a `<code>:<unix ms>` reason.
pub fn wait_time(reason: &str, code: &str) -> Option<i64> {
    reason.strip_prefix(code)?.strip_prefix(':')?.parse().ok()
}

/// True for the waits the daemon lifts by itself (schedule, window, network, power).
/// "Resume all" leaves these alone; the row offers "Start now" instead.
pub fn is_automation_wait(reason: &str) -> bool {
    reason == WAIT_UNMETERED
        || reason == WAIT_POWER
        || wait_time(reason, WAIT_START_AT).is_some()
        || wait_time(reason, WAIT_WINDOW).is_some()
}

/// Opaque, stable identity of a job (the daemon's job id as text).
pub type JobKey = String;

/// Why a job failed, in the classes the engine reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailClass {
    /// Timeouts and resets that kept happening.
    Transient,
    /// The link expired or needs a sign-in.
    NeedsInput,
    /// The file is gone (404, 410) or TLS validation failed.
    Permanent,
    /// The server broke the range/validator rules.
    Protocol,
    /// The checksum did not match.
    Integrity,
    /// Disk full, permission denied, missing folder.
    Local,
}

/// Job lifecycle as the UI cares about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateInput {
    /// Accepted, not started.
    Queued,
    /// Asking the server about the file.
    Resolving,
    /// Bytes are moving.
    Transferring,
    /// Final checksum.
    Verifying,
    /// Moving the file into place.
    Materialising,
    /// Finished.
    Done,
    /// Paused by the user.
    Paused,
    /// Waiting for a condition; the text is a stable reason code.
    Waiting(String),
    /// Failed for good.
    Failed {
        /// Class of the failure.
        class: FailClass,
        /// Detail from the engine (no secrets).
        message: String,
    },
    /// Cancelled by the user.
    Cancelled,
}

impl StateInput {
    /// Done, failed or cancelled: the job will not move by itself any more.
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            StateInput::Done | StateInput::Failed { .. } | StateInput::Cancelled
        )
    }
}

/// One part (byte range) of a ranged download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartInput {
    /// First byte.
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
    /// Bytes written from `start`.
    pub done: u64,
    /// A connection is on it right now.
    pub active: bool,
    /// Another of the person's devices is fetched it.
    pub peer: bool,
}

/// How the person's devices share a download.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TogetherInput {
    /// Why no other device helps (any more).
    pub note: Option<String>,
    /// Name and fetched bytes of the devices that take part, this one first. Empty when
    /// this device does it alone.
    pub devices: Vec<(String, u64)>,
    /// Ranges other devices fetched, in order.
    pub theirs: Vec<(u64, u64)>,
}

impl TogetherInput {
    /// Mark the parts others fetched. A part that several devices fetched is cut there.
    pub(crate) fn mark(&self, parts: &mut Vec<PartInput>) {
        if self.theirs.is_empty() {
            return;
        }
        let mut out = Vec::with_capacity(parts.len());
        for p in parts.drain(..) {
            if p.active || p.done < p.end - p.start {
                out.push(p);
                continue;
            }
            let mut at = p.start;
            let mut add = |start: u64, end: u64, peer: bool| {
                if start < end {
                    out.push(PartInput {
                        start,
                        end,
                        done: end - start,
                        active: false,
                        peer,
                    });
                }
            };
            for &(a, b) in &self.theirs {
                let (a, b) = (a.max(at), b.min(p.end));
                if a < b {
                    add(at, a, false);
                    add(a, b, true);
                    at = b;
                }
            }
            add(at, p.end, false);
        }
        *parts = out;
    }
}

/// One file of a torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFileInput {
    /// Position in the torrent (what the select call takes).
    pub index: u32,
    /// Path inside the torrent, `/`-separated.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// Whether the file is downloaded.
    pub selected: bool,
    /// Downloaded before the others.
    pub first: bool,
}

/// What the torrent is doing right now (also sent with every progress event).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TorrentLiveInput {
    /// Connected peers.
    pub peers: u32,
    /// Of those, peers with the whole torrent.
    pub seeds: u32,
    /// Download speed, bytes per second.
    pub down_bps: u64,
    /// Upload speed, bytes per second.
    pub up_bps: u64,
    /// Verified bytes per file, in torrent order.
    pub file_done: Vec<u64>,
    /// Cells of the piece map, 0 (none) to 255 (all).
    pub piece_map: Vec<u8>,
    /// Seeding after the download finished.
    pub seeding: bool,
}

/// A torrent job: its files and its live numbers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TorrentInput {
    /// Torrent name.
    pub name: String,
    /// Info-hash (v1), 40 hex digits.
    pub info_hash: String,
    /// The files; empty until the file list is known.
    pub files: Vec<TorrentFileInput>,
    /// Peers, speeds, per-file progress.
    pub live: TorrentLiveInput,
    /// The job's own download limit, bytes per second.
    pub limit_down: Option<u64>,
    /// The job's own upload limit, bytes per second.
    pub limit_up: Option<u64>,
}

/// What the receipt of a finished job says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptInput {
    /// Final path of the file.
    pub path: String,
    /// The files of a torrent that are there (positions in the torrent).
    pub files: Vec<u32>,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256, lower-case hex.
    pub sha256: String,
    /// BLAKE3, lower-case hex.
    pub blake3: String,
    /// `Some(true)` when an expected checksum was given and matched.
    pub verified: Option<bool>,
    /// Came from the local cache without a transfer.
    pub from_cache: bool,
    /// Unix ms.
    pub finished_at_ms: i64,
    /// What the file checks found; `None` = not checked.
    pub publisher: Option<PublisherInput>,
}

/// What the file checks of a finished download found (information only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublisherInput {
    /// Listed in a manifest the site signed with the key NDM has for it.
    SiteSigned {
        /// The site.
        domain: String,
    },
    /// Matches a checksum published next to it.
    ChecksumMatch {
        /// The site.
        domain: String,
        /// `sha256` or `sha512`.
        algo: String,
    },
    /// The site lists this file but it differs.
    Mismatch {
        /// The site.
        domain: String,
    },
    /// The site's signing key changed without a handover; the new key is not trusted.
    KeyChanged {
        /// The site.
        domain: String,
        /// The key to trust if the person says so.
        new_key_id: String,
    },
    /// A check could not be completed.
    CheckFailed {
        /// The site.
        domain: String,
        /// Why, in words.
        reason: String,
    },
    /// Checked; nothing to say.
    Nothing,
}

impl PublisherInput {
    /// True when the file matches what its site published (the row's check mark).
    pub fn is_match(&self) -> bool {
        matches!(
            self,
            PublisherInput::SiteSigned { .. } | PublisherInput::ChecksumMatch { .. }
        )
    }
}

/// A whole job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobInput {
    /// Identity.
    pub key: JobKey,
    /// State.
    pub state: StateInput,
    /// The link as requested (may carry a query; never shown in full).
    pub url: String,
    /// Folder the file goes to.
    pub dest_dir: String,
    /// File name once known; empty before.
    pub filename: String,
    /// Total size when known.
    pub size: Option<u64>,
    /// Bytes written so far.
    pub bytes_done: u64,
    /// Smoothed speed, bytes per second.
    pub speed_bps: u64,
    /// Parts of the file; empty when unknown.
    pub parts: Vec<PartInput>,
    /// Name of the checksum the person asked for (`sha256`), if any.
    pub expect: Option<String>,
    /// Present when done.
    pub receipt: Option<ReceiptInput>,
    /// Unix ms.
    pub created_at_ms: i64,
    /// Unix ms.
    pub updated_at_ms: i64,
    /// Set for a torrent.
    pub torrent: Option<TorrentInput>,
    /// Fetched from the front, to be played while the rest arrives.
    pub play_early: bool,
    /// The server cannot send parts of the file: one connection, no way to go on after a
    /// pause, nothing to play before the end.
    pub no_parts: bool,
    /// A video that a site sends in pieces (HLS, DASH): its size is not known until the
    /// end, and it can be played while it arrives, from its first piece on.
    pub in_pieces: bool,
    /// Set when other devices were asked to help.
    pub together: Option<TogetherInput>,
    /// Who the person lets help. `None` where that is not to be chosen: a copy of a file
    /// that another device downloaded.
    pub helpers: Option<Helpers>,
}

/// Who the person lets help with a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Helpers {
    /// Only this device.
    #[default]
    ThisDevice,
    /// All of the person's devices that are willing.
    All,
    /// Devices named when it was started.
    Chosen,
}

impl JobInput {
    /// `(there, all)` for a percentage, when that can be told: by size, or for a video
    /// in pieces by the one part that stands for its playing time.
    pub(crate) fn share(&self) -> Option<(u64, u64)> {
        match (self.size, self.parts.as_slice()) {
            (Some(all), _) => (all > 0).then_some((self.bytes_done, all)),
            (None, [part]) if self.in_pieces => {
                let all = part.end.saturating_sub(part.start);
                (all > 0).then_some((part.done, all))
            }
            (None, _) => None,
        }
    }

    /// Every byte is there and only the saving is left. Not for a video in pieces, whose
    /// size is a guess, nor for a torrent that is seeding.
    pub(crate) fn all_there(&self) -> bool {
        !self.in_pieces
            && !self.torrent.as_ref().is_some_and(|t| t.live.seeding)
            && self.size.is_some_and(|s| s > 0 && self.bytes_done >= s)
    }

    /// Time left at the current speed, when it can be told.
    pub(crate) fn time_left(&self) -> Option<crate::format::Eta> {
        let (there, all) = self.share()?;
        // The likely size of a video in pieces can turn out too small near the end.
        let there = if self.in_pieces {
            there.min(all - 1)
        } else {
            there
        };
        crate::format::eta(there, Some(all), self.speed_bps)
    }
}

/// Live numbers of a running job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressInput {
    /// Which job.
    pub key: JobKey,
    /// Bytes written.
    pub bytes_done: u64,
    /// Total when known.
    pub size: Option<u64>,
    /// Bytes per second.
    pub speed_bps: u64,
    /// File name when known (empty otherwise).
    pub filename: String,
    /// Parts, empty when unknown.
    pub parts: Vec<PartInput>,
    /// Live numbers of a torrent.
    pub torrent: Option<TorrentLiveInput>,
}

/// One change to the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A job was created.
    Added(Box<JobInput>),
    /// A job changed state (or other stored fields).
    Changed(Box<JobInput>),
    /// Throughput numbers.
    Progress(ProgressInput),
    /// A job was deleted.
    Removed(JobKey),
}

/// Everything the list model understands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A full list, with the event cursor it corresponds to. Replaces all
    /// rows (also used after a `resync`).
    Snapshot {
        /// Daemon run.
        epoch: String,
        /// Last event already reflected.
        seq: u64,
        /// All jobs.
        jobs: Vec<JobInput>,
    },
    /// An event from the stream.
    Event {
        /// Daemon run.
        epoch: String,
        /// Sequence number within the epoch.
        seq: u64,
        /// The change.
        change: Change,
    },
    /// The stream is connected.
    Connected,
    /// The daemon cannot be reached; the client keeps retrying.
    Disconnected {
        /// For the log.
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_are_cut_where_another_device_fetched() {
        let part = |start, end, done| PartInput {
            start,
            end,
            done,
            active: false,
            peer: false,
        };
        let t = TogetherInput {
            theirs: vec![(10, 20), (30, 60)],
            ..TogetherInput::default()
        };
        let mut parts = vec![part(0, 40, 40), part(40, 50, 3), part(50, 70, 20)];
        t.mark(&mut parts);
        let got: Vec<_> = parts.iter().map(|p| (p.start, p.end, p.peer)).collect();
        assert_eq!(
            got,
            [
                (0, 10, false),
                (10, 20, true),
                (20, 30, false),
                (30, 40, true),
                (40, 50, false),
                (50, 60, true),
                (60, 70, false)
            ]
        );
        assert_eq!(parts.iter().map(|p| p.done).sum::<u64>(), 63);
    }
}
