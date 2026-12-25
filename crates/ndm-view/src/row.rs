//! The view-model of one list row (design: DownloadRow + StateText).

use crate::format;
use crate::input::{FailClass, Helpers, JobInput, PublisherInput, StateInput, TorrentInput};
use crate::job::Job;
use crate::segments::{Segment, segments};
use crate::strings::Strings;

/// What the UI needs besides the data: the time, the time zone, the home folder.
#[derive(Debug, Clone, Default)]
pub struct ViewCtx {
    /// Now, unix milliseconds. Passed in so output is reproducible.
    pub now_ms: i64,
    /// Minutes east of UTC.
    pub utc_offset_min: i32,
    /// The home folder, shown as `~`.
    pub home: Option<String>,
    /// The person has another paired device, so there is someone to help.
    pub other_devices: bool,
}

/// How a piece of text is coloured. Everything is muted unless it means something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// `ink-muted`.
    Muted,
    /// `ink`.
    Normal,
    /// `peer`: from another of your devices.
    Peer,
    /// `ok`: the check mark only.
    Ok,
    /// `warn`: waiting, always with the reason.
    Warn,
    /// `danger`: failed, always with the fix.
    Danger,
}

/// A run of text in one tone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// The words.
    pub text: String,
    /// Their colour.
    pub tone: Tone,
}

impl Run {
    pub(crate) fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
        }
    }
}

/// Things a person can do with a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Open in a media player, also while it is still being downloaded.
    Play,
    /// Pause.
    Pause,
    /// Continue a paused, waiting, cancelled or failed job.
    Resume,
    /// Run a job that waits for its time, the window or a condition, right now.
    StartNow,
    /// Stop (can be resumed).
    Cancel,
    /// Forget the job and keep the file on disk ("Remove from list").
    Remove,
    /// Open the folder with the file in it.
    ShowInFolder,
    /// The fix button of a failed row.
    TryAgain,
    /// Let the person's other devices help with it from now on.
    UseAllDevices,
    /// Let them help no longer.
    OnlyThisDevice,
    /// Forget the job and move its file (or the partial file) to the trash.
    MoveToTrash,
    /// Forget the job and delete its file (or the partial file) for good.
    DeletePermanently,
}

impl Action {
    /// Message id of its button label.
    pub fn label_id(self) -> &'static str {
        match self {
            Action::Play => "action-play",
            Action::Pause => "action-pause",
            Action::Resume => "action-resume",
            Action::StartNow => "action-start-now",
            Action::Cancel => "action-cancel",
            Action::Remove => "action-remove",
            Action::ShowInFolder => "action-show-in-folder",
            Action::TryAgain => "action-try-again",
            Action::UseAllDevices => "action-all-devices",
            Action::OnlyThisDevice => "action-only-this-device",
            Action::MoveToTrash => "action-trash",
            Action::DeletePermanently => "action-delete-permanently",
        }
    }

    /// Drawn in the `danger` colour: only what cannot be undone.
    pub fn is_danger(self) -> bool {
        matches!(self, Action::DeletePermanently)
    }
}

/// The buttons of the details pane, most useful first. Removing and deleting
/// are in [`menu_actions`] (the "More" menu), not here.
pub fn actions(state: &StateInput) -> Vec<Action> {
    match state {
        StateInput::Queued
        | StateInput::Resolving
        | StateInput::Transferring
        | StateInput::Verifying
        | StateInput::Materialising => vec![Action::Pause, Action::Cancel],
        StateInput::Waiting(why) if crate::input::is_automation_wait(why) => {
            vec![Action::StartNow, Action::Cancel]
        }
        StateInput::Paused | StateInput::Waiting(_) => vec![Action::Resume, Action::Cancel],
        StateInput::Cancelled => vec![Action::Resume],
        StateInput::Failed { .. } => vec![Action::TryAgain],
        StateInput::Done => vec![Action::ShowInFolder],
    }
}

/// The "More" menu of a row, of the details pane and of the right-click menu.
/// "Show in folder" only for a finished file; for an unfinished download the
/// trash and delete entries apply to the partial file.
pub fn menu_actions(state: &StateInput) -> Vec<Action> {
    let mut v = Vec::with_capacity(4);
    if matches!(state, StateInput::Done) {
        v.push(Action::ShowInFolder);
    }
    v.extend([
        Action::Remove,
        Action::MoveToTrash,
        Action::DeletePermanently,
    ]);
    v
}

/// Who may help, where the person can choose that now: a file from a website or a
/// torrent that has not ended, when there is another device. Not a video in pieces, and
/// not while the file is checked or saved.
pub fn helpers_choice(i: &JobInput, other_devices: bool) -> Option<Helpers> {
    let open = matches!(
        i.state,
        StateInput::Queued
            | StateInput::Resolving
            | StateInput::Transferring
            | StateInput::Paused
            | StateInput::Waiting(_)
            | StateInput::Failed { .. }
    );
    i.helpers.filter(|_| open && other_devices && !i.in_pieces)
}

/// [`menu_actions`] of one download, with the choice of who helps before what removes it.
pub fn job_menu(i: &JobInput, other_devices: bool) -> Vec<Action> {
    let mut v = menu_actions(&i.state);
    if let Some(now) = helpers_choice(i, other_devices) {
        let switch = match now {
            Helpers::ThisDevice => Action::UseAllDevices,
            Helpers::All | Helpers::Chosen => Action::OnlyThisDevice,
        };
        let at = v.iter().position(|a| *a == Action::Remove).unwrap_or(0);
        v.insert(at, switch);
    }
    v
}

/// A video or audio file (for a torrent: one of the files that are downloaded).
pub fn is_media(i: &crate::JobInput) -> bool {
    use ndm_types::media::is_playable;
    match &i.torrent {
        Some(t) => t.files.iter().any(|f| f.selected && is_playable(&f.path)),
        None => {
            is_playable(&i.filename) || i.receipt.as_ref().is_some_and(|r| is_playable(&r.path))
        }
    }
}

/// Whether it can be played now: a media file that is there, or that is coming from the
/// front (torrents and videos in pieces always do).
pub fn can_play(i: &crate::JobInput) -> bool {
    // A video in pieces counts no bytes before its first piece is written.
    let coming = matches!(i.state, StateInput::Transferring)
        && i.bytes_done > 0
        && !i.no_parts
        && (i.play_early || i.torrent.is_some() || i.in_pieces);
    (coming || matches!(i.state, StateInput::Done)) && is_media(i)
}

/// The play/pause icon button on a row: pause what moves, resume what rests.
/// A failed row has its "Try again" text button instead; a finished one has none.
pub fn toggle_icon(state: &StateInput) -> Option<Action> {
    match state {
        StateInput::Failed { .. } | StateInput::Done => None,
        other => toggle_action(other),
    }
}

/// Pausing would throw away what is there: the server cannot go on from the middle.
pub fn pause_starts_over(i: &crate::JobInput) -> bool {
    i.no_parts && i.bytes_done > 0 && matches!(i.state, StateInput::Transferring)
}

/// "Remove from list" asks first only when it also deletes the partial file.
pub fn remove_needs_confirm(state: &StateInput) -> bool {
    !matches!(state, StateInput::Done)
}

/// The action the Space key triggers: pause what runs, resume what rests.
pub fn toggle_action(state: &StateInput) -> Option<Action> {
    match state {
        StateInput::Queued
        | StateInput::Resolving
        | StateInput::Transferring
        | StateInput::Verifying
        | StateInput::Materialising => Some(Action::Pause),
        StateInput::Paused | StateInput::Waiting(_) | StateInput::Cancelled => Some(Action::Resume),
        StateInput::Failed { .. } => Some(Action::TryAgain),
        StateInput::Done => None,
    }
}

/// Parts the person is told about. A download that devices may share is cut into many
/// pieces; only those under way count.
pub(crate) fn parts_at_once(i: &JobInput) -> usize {
    if i.together.is_some() {
        i.parts.iter().filter(|p| p.active).count()
    } else {
        i.parts.len()
    }
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq)]
pub struct RowVm {
    /// Stable row id.
    pub id: crate::job::RowId,
    /// File name (or what the link suggests until it is known).
    pub name: String,
    /// Icon and colour of the tile.
    pub kind: crate::FileKind,
    /// "43%" while the size is known and it is not finished, else empty.
    pub percent: String,
    /// The line under the name, in coloured runs.
    pub secondary: Vec<Run>,
    /// Top right: "18.4 of 42.5 GB" or "754 MB". Show in Geist Mono.
    pub figure: String,
    /// Bottom right: "61 MB/s" while moving, else empty.
    pub speed: String,
    /// The progress bar (empty when `show_bar` is false).
    pub segments: Vec<Segment>,
    /// Finished and failed rows have no bar.
    pub show_bar: bool,
    /// The play/pause icon button shown on hover and on the selected row.
    pub toggle: Option<Action>,
    /// Show the icon that opens it in a player.
    pub play: bool,
    /// The "More" menu (also the right-click menu).
    pub menu: Vec<Action>,
    /// A failed row shows one fix button inline.
    pub fix: Option<Action>,
    /// What a screen reader says for the row.
    pub label: String,
}

impl RowVm {
    /// The secondary line as plain text.
    pub fn secondary_text(&self) -> String {
        self.secondary.iter().map(|r| r.text.as_str()).collect()
    }
}

/// "11:08" today, "Yesterday 11:08", else "12 Dec".
pub(crate) fn when(s: &Strings, ms: i64, ctx: &ViewCtx) -> String {
    let t = format::LocalTime::new(ms, ctx.utc_offset_min);
    let today = format::LocalTime::new(ctx.now_ms, ctx.utc_offset_min).day;
    if t.day == today {
        s.f("time-today", &[("time", t.clock().into())])
    } else if t.day == today - 1 {
        s.f("time-yesterday", &[("time", t.clock().into())])
    } else {
        s.f("time-date", &[("date", t.short_date().into())])
    }
}

/// The failure sentence and its fix.
pub(crate) fn fail_text(s: &Strings, class: FailClass, message: &str) -> String {
    match class {
        FailClass::NeedsInput => s.t("fail-needs-input"),
        FailClass::Permanent if message.contains(ndm_types::TLS_FAILED) => s.t("fail-certificate"),
        FailClass::Permanent => s.t("fail-permanent"),
        FailClass::Transient => s.t("fail-transient"),
        FailClass::Protocol => s.t("fail-protocol"),
        FailClass::Integrity => s.t("fail-integrity"),
        FailClass::Local => s.f(
            "fail-local",
            &[("message", message.trim_end_matches('.').into())],
        ),
    }
}

/// "6 min left" and friends.
pub(crate) fn eta_text(s: &Strings, e: format::Eta) -> String {
    use format::Eta;
    match e {
        Eta::Seconds(n) => s.f("tail-eta-seconds", &[("n", n.into())]),
        Eta::Minutes(n) => s.f("tail-eta-minutes", &[("n", n.into())]),
        Eta::Hours(h, m) => s.f("tail-eta-hours", &[("h", h.into()), ("m", m.into())]),
        Eta::Days(d, h) => s.f("tail-eta-days", &[("d", d.into()), ("h", h.into())]),
    }
}

/// The state phrase at the end of the secondary line (StateText).
pub(crate) fn state_runs(s: &Strings, i: &JobInput, ctx: &ViewCtx) -> Vec<Run> {
    let muted = |t: String| vec![Run::new(t, Tone::Muted)];
    match &i.state {
        StateInput::Queued => muted(s.t("tail-queued")),
        StateInput::Resolving => muted(s.t("tail-resolving")),
        StateInput::Transferring => {
            let tail = match i.time_left() {
                Some(e) => eta_text(s, e),
                None if i.all_there() => s.t("tail-saving"),
                // It has been running, but nothing comes in: not a start.
                None if i.bytes_done > 0 && i.speed_bps == 0 => s.t("tail-no-data"),
                None => s.t("tail-starting"),
            };
            muted(tail)
        }
        StateInput::Verifying => muted(s.t("tail-verifying")),
        StateInput::Materialising => muted(s.t("tail-saving")),
        StateInput::Paused => muted(s.t("tail-paused")),
        StateInput::Cancelled => muted(s.t("tail-cancelled")),
        StateInput::Waiting(why) => waiting_runs(s, why, ctx),
        StateInput::Failed { class, message } => {
            vec![Run::new(fail_text(s, *class, message), Tone::Danger)]
        }
        StateInput::Done => {
            // A file that is not what its site published says so in the row too.
            if let Some(PublisherInput::Mismatch { domain, .. }) =
                i.receipt.as_ref().and_then(|r| r.publisher.as_ref())
            {
                return vec![Run::new(
                    s.f(
                        "tail-publisher-mismatch",
                        &[("domain", domain.as_str().into())],
                    ),
                    Tone::Danger,
                )];
            }
            let (verified, cache, at) = match &i.receipt {
                Some(r) => (
                    r.verified == Some(true) || r.from_cache,
                    r.from_cache,
                    Some(when(s, r.finished_at_ms, ctx)),
                ),
                None => (false, false, None),
            };
            // "Verified" is a digest the person gave; what a site signed or published has
            // its own words.
            let published = if verified {
                None
            } else {
                match i.receipt.as_ref().and_then(|r| r.publisher.as_ref()) {
                    Some(PublisherInput::SiteSigned { domain }) => {
                        Some(s.f("tail-signed-by", &[("domain", domain.as_str().into())]))
                    }
                    Some(PublisherInput::ChecksumMatch { .. }) => {
                        Some(s.t("tail-matches-published"))
                    }
                    _ => None,
                }
            };
            let verified = verified || published.is_some();
            let text = match (cache, published, verified, at) {
                (true, _, _, _) => s.t("tail-verified-cache"),
                (_, Some(t), _, _) => t,
                (_, _, true, Some(w)) => s.f("tail-verified-at", &[("when", w.into())]),
                (_, _, true, None) => s.t("tail-verified"),
                (_, _, false, Some(w)) => s.f("tail-done-at", &[("when", w.into())]),
                (_, _, false, None) => s.t("tail-done"),
            };
            if verified {
                vec![
                    Run::new("\u{2713}", Tone::Ok),
                    Run::new(format!(" {text}"), Tone::Muted),
                ]
            } else {
                muted(text)
            }
        }
    }
}

/// "Starts at 01:00", "Starts tomorrow at 01:00", "Starts 5 Mar at 01:00" (or the window's wording).
fn future_text(s: &Strings, ms: i64, ctx: &ViewCtx, ids: [&str; 3]) -> String {
    let t = format::LocalTime::new(ms, ctx.utc_offset_min);
    let today = format::LocalTime::new(ctx.now_ms, ctx.utc_offset_min).day;
    if t.day <= today {
        s.f(ids[0], &[("time", t.clock().into())])
    } else if t.day == today + 1 {
        s.f(ids[1], &[("time", t.clock().into())])
    } else {
        s.f(
            ids[2],
            &[("date", t.short_date().into()), ("time", t.clock().into())],
        )
    }
}

/// Why a job waits, in words. A schedule is calm (muted); a condition that
/// needs the person's attention is `warn`.
fn waiting_runs(s: &Strings, why: &str, ctx: &ViewCtx) -> Vec<Run> {
    use crate::input::{
        WAIT_DISK_SPACE, WAIT_POWER, WAIT_START_AT, WAIT_TORRENT_ACTIVE, WAIT_UNMETERED,
        WAIT_WINDOW, wait_time,
    };
    if let Some(ms) = wait_time(why, WAIT_START_AT) {
        let ids = ["tail-start-today", "tail-start-tomorrow", "tail-start-date"];
        return vec![Run::new(future_text(s, ms, ctx, ids), Tone::Muted)];
    }
    if let Some(ms) = wait_time(why, WAIT_WINDOW) {
        let ids = [
            "tail-window-today",
            "tail-window-tomorrow",
            "tail-window-date",
        ];
        return vec![Run::new(future_text(s, ms, ctx, ids), Tone::Muted)];
    }
    let t = match why {
        w if w == WAIT_DISK_SPACE => s.t("tail-waiting-disk"),
        w if w == WAIT_TORRENT_ACTIVE => s.t("tail-waiting-torrent"),
        w if w == WAIT_UNMETERED => s.t("tail-waiting-unmetered"),
        w if w == WAIT_POWER => s.t("tail-waiting-power"),
        w => s.f("tail-waiting-other", &[("reason", w.into())]),
    };
    vec![Run::new(t, Tone::Warn)]
}

/// Selected files that are complete, and how many are selected.
pub(crate) fn files_done(t: &TorrentInput) -> (usize, usize) {
    let selected: Vec<_> = t.files.iter().filter(|f| f.selected).collect();
    let done = selected
        .iter()
        .filter(|f| t.live.file_done.get(f.index as usize).copied().unwrap_or(0) >= f.size)
        .count();
    (done, selected.len())
}

/// "12 peers" or "Looking for peers".
pub(crate) fn peers_text(s: &Strings, t: &TorrentInput) -> String {
    if t.live.peers == 0 {
        s.t("torrent-no-peers")
    } else {
        s.f("torrent-peers", &[("n", u64::from(t.live.peers).into())])
    }
}

/// The secondary line of a torrent: "12 peers · 3 of 5 files · 4 min left".
fn torrent_runs(s: &Strings, i: &JobInput, t: &TorrentInput, ctx: &ViewCtx) -> Vec<Run> {
    let sep = || Run::new(" \u{b7} ", Tone::Muted);
    let (done, total) = files_done(t);
    let mut runs = Vec::new();
    if matches!(i.state, StateInput::Transferring) {
        runs.push(Run::new(peers_text(s, t), Tone::Muted));
        if t.live.seeding {
            runs.insert(0, sep());
            runs.insert(0, Run::new(s.t("torrent-seeding"), Tone::Muted));
            return runs;
        }
        if total > 0 {
            runs.push(sep());
            runs.push(Run::new(
                s.f(
                    "torrent-files-progress",
                    &[("done", done.into()), ("total", total.into())],
                ),
                Tone::Muted,
            ));
        }
        runs.push(sep());
    } else if total > 0 {
        runs.push(Run::new(
            s.f("torrent-files-count", &[("n", total.into())]),
            Tone::Muted,
        ));
        runs.push(sep());
    }
    runs.extend(state_runs(s, i, ctx));
    runs
}

/// Is the job moving bytes (its bar uses the ink colour)?
pub(crate) fn is_moving(state: &StateInput) -> bool {
    matches!(
        state,
        StateInput::Resolving
            | StateInput::Transferring
            | StateInput::Verifying
            | StateInput::Materialising
    )
}

/// "18.4 of 42.5 GB", "754 MB", or "" when nothing is known yet.
pub(crate) fn figure(i: &JobInput) -> String {
    if let (StateInput::Done, Some(r)) = (&i.state, &i.receipt) {
        return format::size(r.size);
    }
    match i.size {
        Some(t) if t > 0 => format::progress(i.bytes_done, t),
        _ if i.bytes_done > 0 => format::size(i.bytes_done),
        _ => String::new(),
    }
}

/// Build the row for `job`.
pub fn row_vm(job: &Job, s: &Strings, ctx: &ViewCtx) -> RowVm {
    let i = &job.input;
    let mut secondary = Vec::new();
    let failed = matches!(i.state, StateInput::Failed { .. });
    // A failed row shows only what went wrong and the fix (as in the mockup).
    match i.torrent.as_ref().filter(|_| !failed) {
        Some(t) => secondary.extend(torrent_runs(s, i, t, ctx)),
        None => {
            if !failed {
                if !job.host().is_empty() {
                    secondary.push(Run::new(job.host(), Tone::Muted));
                    secondary.push(Run::new(" \u{b7} ", Tone::Muted));
                }
                let moving = matches!(i.state, StateInput::Transferring);
                if let Some(t) = i
                    .together
                    .as_ref()
                    .filter(|t| moving && t.devices.len() > 1)
                {
                    let n = [("n", t.devices.len().into())];
                    secondary.push(Run::new(s.f("devices-count", &n), Tone::Peer));
                    secondary.push(Run::new(" \u{b7} ", Tone::Muted));
                } else if moving && parts_at_once(i) > 1 {
                    secondary.push(Run::new(
                        s.f("parts-count", &[("n", parts_at_once(i).into())]),
                        Tone::Muted,
                    ));
                    secondary.push(Run::new(" \u{b7} ", Tone::Muted));
                }
            }
            secondary.extend(state_runs(s, i, ctx));
        }
    }

    let moving = matches!(i.state, StateInput::Transferring) && !i.all_there();
    let speed = if moving && i.speed_bps > 0 {
        format::speed(i.speed_bps)
    } else {
        String::new()
    };
    let show_bar = !matches!(i.state, StateInput::Done | StateInput::Failed { .. });
    let segs = if show_bar {
        segments(&i.parts, i.bytes_done, i.size, is_moving(&i.state))
    } else {
        Vec::new()
    };
    let figure = figure(i);
    let mut vm = RowVm {
        id: job.id,
        name: job.name().to_owned(),
        kind: crate::FileKind::of_job(i, job.name()),
        percent: match i.share() {
            Some((done, all)) if show_bar && done > 0 => format::percent(done, all),
            _ => String::new(),
        },
        secondary,
        figure,
        speed,
        segments: segs,
        show_bar,
        toggle: toggle_icon(&i.state),
        play: can_play(i),
        menu: can_play(i)
            .then_some(Action::Play)
            .into_iter()
            .chain(job_menu(i, ctx.other_devices))
            .collect(),
        fix: failed.then_some(Action::TryAgain),
        label: String::new(),
    };
    let status = vm.secondary_text();
    vm.label = [vm.name.as_str(), status.as_str(), vm.figure.as_str()]
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    vm
}
