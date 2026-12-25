//! The view-model of the details pane (right side of the main window).

use crate::format;
use crate::input::{Helpers, JobInput, PublisherInput, StateInput};
use crate::job::{Job, RowId};
use crate::row::{
    Action, Run, Tone, ViewCtx, actions, eta_text, helpers_choice, is_moving, job_menu,
    parts_at_once, peers_text, state_runs, when,
};
use crate::segments::{Piece, Segment, Who, pieces, segments};
use crate::strings::Strings;
use crate::text;

/// Cells of the piece map.
pub const PIECE_CELLS: usize = 168;

/// A label and its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    /// "Speed".
    pub label: String,
    /// "53 MB/s".
    pub value: String,
    /// Colour of the value.
    pub tone: Tone,
    /// Show the value in Geist Mono (figures, paths).
    pub mono: bool,
}

/// One part's own bar.
#[derive(Debug, Clone, PartialEq)]
pub struct PartBar {
    /// "Part 1 · This computer".
    pub label: String,
    /// "64%".
    pub percent: String,
    /// 0..=1.
    pub fill: f32,
    /// Whose colour.
    pub who: Who,
}

/// One file of a torrent in the details pane.
#[derive(Debug, Clone, PartialEq)]
pub struct FileVm {
    /// Position in the torrent (what the select call takes).
    pub index: u32,
    /// Name without its folder.
    pub name: String,
    /// "1.2 GB".
    pub size: String,
    /// "64%".
    pub percent: String,
    /// 0..=1.
    pub fill: f32,
    /// Downloaded before the others.
    pub first: bool,
    /// It can be opened in a media player now.
    pub playable: bool,
}

/// A hash, shortened for display with the full value to copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HashVm {
    /// "SHA-256".
    pub label: String,
    /// `sha256:9f2c41…7be41a`.
    pub short: String,
    /// The whole digest.
    pub full: String,
}

/// The speed limit fields of a torrent in the details pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitsVm {
    /// "Download limit".
    pub down_label: String,
    /// "Upload limit".
    pub up_label: String,
    /// "2M"; empty = no limit (what [`ndm_types::torrent::parse_rate`] reads back).
    pub down: String,
    /// "500K".
    pub up: String,
    /// "no limit", shown in an empty field.
    pub placeholder: String,
    /// The fields can be changed (the job is not finished).
    pub editable: bool,
}

/// Everything the details pane shows for one download.
#[derive(Debug, Clone, PartialEq)]
pub struct DetailsVm {
    /// Row identity.
    pub id: RowId,
    /// File name.
    pub title: String,
    /// Icon and colour of the tile.
    pub kind: crate::FileKind,
    /// "huggingface.co/meta-llama".
    pub subtitle: String,
    /// The big figure ("43%"); empty for finished and failed jobs.
    pub big: String,
    /// State in words (StateText), coloured.
    pub state: Vec<Run>,
    /// "8 parts at once".
    pub parts_summary: String,
    /// The 8 px bar.
    pub segments: Vec<Segment>,
    /// Per-part bars (empty when the parts are not known).
    pub parts: Vec<PartBar>,
    /// The piece map; empty for finished jobs.
    pub pieces: Vec<Piece>,
    /// Label and value pairs.
    pub facts: Vec<Fact>,
    /// SHA-256 and BLAKE3 of a finished file.
    pub hashes: Vec<HashVm>,
    /// Show the icon that opens it in a player.
    pub play: bool,
    /// The tick "Play as soon as possible"; `None` where it makes no sense.
    pub play_early: Option<bool>,
    /// What the server cannot do and what that means here; empty when all is well.
    pub server_note: String,
    /// Buttons.
    pub actions: Vec<Action>,
    /// The "More" menu: the same entries as the row's.
    pub menu: Vec<Action>,
    /// Folder to open for "Show in folder" (the file's folder once finished).
    pub folder: String,
    /// What a screen reader says for the piece map.
    pub pieces_label: String,
    /// What the file checks found, in words (empty when there is nothing to say):
    /// "Signed by example.org" or "Matches the SHA-256 published next to it" after a check
    /// mark, a `danger` sentence with the fix for a file that does not match, the
    /// key-change sentence, or a muted note when a check could not be made.
    pub publisher: Vec<Run>,
    /// Buttons that go with the file checks: "Trust the new key" (after a key change)
    /// and "Check again" (finished downloads from an https site).
    pub check_actions: Vec<CheckAction>,
    /// The files of a torrent that are downloaded, at most [`FILES_SHOWN`]. Empty for
    /// other downloads.
    pub files: Vec<FileVm>,
    /// "and 12 more"; empty when all are listed.
    pub files_more: String,
    /// The button that opens the whole list ("Choose files…", "Get more files…").
    pub files_button: Option<String>,
    /// "3 of 5 files · 1.2 GB" above the file list.
    pub files_summary: String,
    /// The job's own speed limits; torrents only.
    pub limits: Option<LimitsVm>,
}

/// A button of the file checks (not an [`Action`]: it is only in the details pane).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckAction {
    /// Run the file checks again.
    CheckAgain,
    /// Trust this key (the id) as the site's signing key from now on.
    TrustNewKey(String),
}

impl CheckAction {
    /// Message id of its button label.
    pub fn label_id(&self) -> &'static str {
        match self {
            CheckAction::CheckAgain => "action-check-again",
            CheckAction::TrustNewKey(_) => "action-trust-new-key",
        }
    }
}

/// Squeeze a torrent's piece map (0..=255 per cell) into `n` cells.
fn torrent_pieces(map: &[u8], n: usize) -> Vec<Piece> {
    if map.is_empty() || n == 0 {
        return vec![Piece::Empty; n];
    }
    (0..n)
        .map(|c| {
            let lo = c * map.len() / n;
            let hi = ((c + 1) * map.len() / n).max(lo + 1).min(map.len());
            let cells = &map[lo..hi];
            let full = cells.iter().filter(|v| **v == 255).count();
            if full == cells.len() {
                Piece::Finished
            } else if cells.iter().any(|v| *v > 0) {
                Piece::InFlight
            } else {
                Piece::Empty
            }
        })
        .collect()
}

fn fact(s: &Strings, id: &str, value: impl Into<String>, mono: bool) -> Fact {
    Fact {
        label: s.t(id),
        value: value.into(),
        tone: Tone::Normal,
        mono,
    }
}

fn time_left(s: &Strings, e: format::Eta) -> String {
    use format::Eta;
    match e {
        Eta::Seconds(n) => s.f("details-time-left-seconds", &[("n", n.into())]),
        Eta::Minutes(n) => s.f("details-time-left-minutes", &[("n", n.into())]),
        Eta::Hours(h, m) => s.f(
            "details-time-left-hours",
            &[("h", h.into()), ("m", m.into())],
        ),
        Eta::Days(d, h) => s.f(
            "details-time-left-days",
            &[("d", d.into()), ("h", h.into())],
        ),
    }
}

/// Parent folder of a path (both separators), or the path itself when it has none.
fn parent(path: &str) -> String {
    path.rsplit_once(['/', '\\']).map_or_else(
        || path.to_owned(),
        |(d, _)| {
            if d.is_empty() {
                "/".to_owned()
            } else {
                d.to_owned()
            }
        },
    )
}

/// Build the details of `job`.
pub fn details_vm(job: &Job, s: &Strings, ctx: &ViewCtx) -> DetailsVm {
    let i: &JobInput = &job.input;
    let finished = matches!(i.state, StateInput::Done);
    let failed = matches!(i.state, StateInput::Failed { .. });
    let moving = is_moving(&i.state);
    let known_total = i.size.filter(|t| *t > 0);
    let share = i.share();

    let big = match (share, finished || failed) {
        (Some((done, all)), false) => format::percent(done, all),
        _ => String::new(),
    };
    let segs = if finished || failed {
        Vec::new()
    } else {
        segments(&i.parts, i.bytes_done, i.size, moving)
    };
    let mut parts = Vec::new();
    let shared = i.together.as_ref().filter(|t| t.devices.len() > 1);
    if !finished && i.parts.len() > 1 && shared.is_none() {
        let many = i.parts.len() > 16; // a 1,000-part list is noise; the bar and map say it
        if !many {
            for (n, p) in i.parts.iter().enumerate() {
                let len = p.end.saturating_sub(p.start).max(1);
                let fill = (p.done as f64 / len as f64).clamp(0.0, 1.0) as f32;
                let who = if !moving {
                    Who::Waiting
                } else if p.peer {
                    Who::Peer
                } else {
                    Who::This
                };
                parts.push(PartBar {
                    label: format!(
                        "{} \u{b7} {}",
                        s.f("details-part", &[("n", (n + 1).into())]),
                        s.t("details-part-this")
                    ),
                    percent: format::percent(p.done, len),
                    fill,
                    who,
                });
            }
        }
    }
    let parts_summary = if let Some(t) = shared.filter(|_| moving) {
        s.f("devices-count", &[("n", t.devices.len().into())])
    } else if matches!(i.state, StateInput::Transferring) && parts_at_once(i) > 1 {
        s.f("details-parts-summary", &[("n", parts_at_once(i).into())])
    } else {
        String::new()
    };
    let cells = if finished || failed {
        Vec::new()
    } else if let Some(t) = i.torrent.as_ref().filter(|t| !t.live.piece_map.is_empty()) {
        torrent_pieces(&t.live.piece_map, PIECE_CELLS)
    } else {
        pieces(&i.parts, i.bytes_done, share.map(|s| s.1), PIECE_CELLS)
    };
    // A torrent's parts are its files: the list below says it, not part bars.
    let is_torrent = i.torrent.is_some();
    let (parts, parts_summary) = if is_torrent {
        (Vec::new(), String::new())
    } else {
        (parts, parts_summary)
    };

    let mut facts = Vec::new();
    let folder;
    if let (StateInput::Done, Some(r)) = (&i.state, &i.receipt) {
        facts.push(fact(s, "details-label-size", format::size(r.size), true));
        facts.push(fact(
            s,
            "details-label-saved-to",
            text::tilde(&r.path, ctx.home.as_deref()),
            true,
        ));
        facts.push(fact(
            s,
            "details-label-finished",
            when(s, r.finished_at_ms, ctx),
            false,
        ));
        let checked = if r.from_cache {
            s.t("details-checked-cache")
        } else if r.verified == Some(true) {
            let algo = expected_label(i.expect.as_deref().unwrap_or("sha256"));
            s.f("details-checked-expected", &[("algo", algo.into())])
        } else if let Some(p) = r.publisher.as_ref().filter(|p| p.is_match()) {
            match p {
                PublisherInput::ChecksumMatch { domain, algo } => s.f(
                    "details-checked-published",
                    &[
                        ("algo", algo_label(algo).into()),
                        ("domain", domain.as_str().into()),
                    ],
                ),
                PublisherInput::SiteSigned { domain } => s.f(
                    "details-checked-site",
                    &[("domain", domain.as_str().into())],
                ),
                _ => s.t("details-checked-none"),
            }
        } else {
            s.t("details-checked-none")
        };
        let mut f = fact(s, "details-label-checked-by", checked, false);
        if r.verified == Some(true) || r.from_cache {
            f.tone = Tone::Normal;
        }
        facts.push(f);
        folder = parent(&r.path);
    } else {
        if moving && i.speed_bps > 0 && !i.all_there() {
            facts.push(fact(
                s,
                "details-label-speed",
                format::speed(i.speed_bps),
                true,
            ));
        }
        if let Some(t) = i.torrent.as_ref() {
            facts.push(fact(s, "details-label-peers", peers_line(s, t), false));
            if t.live.up_bps > 0 {
                facts.push(fact(
                    s,
                    "details-label-upload",
                    format::speed(t.live.up_bps),
                    true,
                ));
            }
        }
        if let Some(t) = known_total {
            facts.push(fact(
                s,
                "details-label-downloaded",
                format::progress(i.bytes_done, t),
                true,
            ));
        } else if i.bytes_done > 0 {
            facts.push(fact(
                s,
                "details-label-downloaded",
                format::size(i.bytes_done),
                true,
            ));
        }
        if let Some(e) = i.time_left()
            && matches!(i.state, StateInput::Transferring)
        {
            facts.push(fact(s, "details-label-time-left", time_left(s, e), false));
        }
        facts.push(fact(
            s,
            "details-label-saved-to",
            text::tilde(&i.dest_dir, ctx.home.as_deref()),
            true,
        ));
        if let Some(algo) = &i.expect {
            let a = expected_label(algo);
            facts.push(fact(
                s,
                "details-label-checked-by",
                s.f("details-checked-expected", &[("algo", a.into())]),
                false,
            ));
        }
        folder = i.dest_dir.clone();
    }

    if let Some(helpers) = helpers_choice(i, ctx.other_devices) {
        let who = s.t(match helpers {
            Helpers::ThisDevice => "action-only-this-device",
            Helpers::All => "add-device-all",
            Helpers::Chosen => "details-helpers-chosen",
        });
        facts.push(fact(s, "details-label-may-help", who, false));
    }

    if let Some(t) = &i.together {
        // What each device fetched of what is there.
        let all: u64 = t.devices.iter().map(|(_, b)| b).sum();
        let who = if t.devices.len() > 1 {
            // Rounded so that they add up: this device, the first, gets what is left.
            let of = |b: u64| (b as f64 * 100.0 / all.max(1) as f64).round() as u64;
            let others: u64 = t.devices[1..].iter().map(|(_, b)| of(*b)).sum();
            let first = if all == 0 {
                0
            } else {
                100u64.saturating_sub(others)
            };
            let share = |(n, (name, b)): (usize, &(String, u64))| {
                format!("{name} {}%", if n == 0 { first } else { of(*b) })
            };
            let all: Vec<_> = t.devices.iter().enumerate().map(share).collect();
            all.join(", ")
        } else {
            t.note.clone().filter(|_| finished).unwrap_or_default()
        };
        if !who.is_empty() && (all > 0 || finished) {
            facts.push(fact(s, "details-label-fetched-by", who, false));
        }
    }

    let mut hashes = Vec::new();
    if let Some(r) = &i.receipt {
        for (label, algo, hex) in [
            ("details-label-sha256", "sha256", &r.sha256),
            ("details-label-blake3", "blake3", &r.blake3),
        ] {
            if !hex.is_empty() {
                hashes.push(HashVm {
                    label: s.t(label),
                    short: format!("{algo}:{}", format::middle(hex, 6, 6)),
                    full: hex.clone(),
                });
            }
        }
    }

    if let Some(t) = i.torrent.as_ref().filter(|t| t.info_hash.len() >= 12) {
        facts.push(fact(
            s,
            "details-label-info-hash",
            format::middle(&t.info_hash, 8, 6),
            true,
        ));
    }
    let files = files(s, i, finished);
    let limits = i.torrent.as_ref().map(|t| LimitsVm {
        down_label: s.t("details-limit-down"),
        up_label: s.t("details-limit-up"),
        down: ndm_types::torrent::rate_text(t.limit_down),
        up: ndm_types::torrent::rate_text(t.limit_up),
        placeholder: s.t("details-limit-none"),
        editable: !i.state.is_final(),
    });

    // The row's short "doesn't match" tail would only repeat the sentence below it.
    let mut state = if matches!(
        i.receipt.as_ref().and_then(|r| r.publisher.as_ref()),
        Some(PublisherInput::Mismatch { .. })
    ) {
        let mut plain = i.clone();
        if let Some(r) = plain.receipt.as_mut() {
            r.publisher = None;
        }
        state_runs(s, &plain, ctx)
    } else {
        state_runs(s, i, ctx)
    };
    if matches!(i.state, StateInput::Transferring)
        && let Some(e) = i.time_left()
    {
        state = vec![Run::new(eta_text(s, e), Tone::Muted)];
    }
    let pieces_label = match share {
        Some((done, all)) if !finished => s.f(
            "details-pieces-label",
            &[("percent", format::percent(done, all).into())],
        ),
        _ => String::new(),
    };
    let publisher = publisher_runs(s, i);
    let check_actions = check_actions(i);
    let play = || crate::row::can_play(i).then_some(Action::Play).into_iter();
    DetailsVm {
        id: job.id,
        title: job.name().to_owned(),
        kind: crate::FileKind::of_job(i, job.name()),
        // A magnet link carries trackers and names: say what it is, not what it contains.
        subtitle: if is_torrent || i.url.starts_with("magnet:") || i.url.starts_with("torrent:") {
            s.t("details-source-torrent")
        } else {
            text::source_label(&i.url)
        },
        big,
        state,
        parts_summary,
        segments: segs,
        parts,
        pieces: cells,
        facts,
        hashes,
        actions: actions(&i.state),
        play: crate::row::can_play(i),
        play_early: offers_play_early(i).then_some(i.play_early),
        server_note: server_note(s, i),
        menu: play().chain(job_menu(i, ctx.other_devices)).collect(),
        folder,
        pieces_label,
        publisher,
        check_actions,
        files: files.list,
        files_more: files.more,
        files_button: files.button,
        files_summary: files.summary,
        limits,
    }
}

/// How an expected digest's algorithm is called.
fn expected_label(algo: &str) -> String {
    match algo {
        "sha256" => "SHA-256".to_owned(),
        "git_sha1" => "Git ID".to_owned(),
        other => other.to_uppercase(),
    }
}

fn algo_label(algo: &str) -> &'static str {
    if algo == "sha512" {
        "SHA-512"
    } else {
        "SHA-256"
    }
}

/// What the file checks found, in words.
fn publisher_runs(s: &Strings, i: &JobInput) -> Vec<Run> {
    let Some(p) = i.receipt.as_ref().and_then(|r| r.publisher.as_ref()) else {
        return Vec::new();
    };
    let ok = |text: String| {
        vec![
            Run::new("\u{2713}", Tone::Ok),
            Run::new(format!(" {text}"), Tone::Normal),
        ]
    };
    match p {
        PublisherInput::SiteSigned { domain } => ok(s.f(
            "details-publisher-site-signed",
            &[("domain", domain.as_str().into())],
        )),
        PublisherInput::ChecksumMatch { domain, algo } => ok(s.f(
            "details-publisher-checksum",
            &[
                ("algo", algo_label(algo).into()),
                ("domain", domain.as_str().into()),
            ],
        )),
        PublisherInput::Mismatch { domain } => vec![Run::new(
            s.f(
                "details-publisher-mismatch",
                &[("domain", domain.as_str().into())],
            ),
            Tone::Danger,
        )],
        PublisherInput::KeyChanged { domain, .. } => vec![Run::new(
            s.f(
                "details-publisher-key-changed",
                &[("domain", domain.as_str().into())],
            ),
            Tone::Normal,
        )],
        PublisherInput::CheckFailed { domain, reason } => vec![Run::new(
            s.f(
                "details-publisher-failed",
                &[
                    ("domain", domain.as_str().into()),
                    ("reason", reason.as_str().into()),
                ],
            ),
            Tone::Muted,
        )],
        PublisherInput::Nothing => Vec::new(),
    }
}

/// The buttons of the file checks: only for a finished download from an https site.
/// Said before it hurts: a pause would throw away what is there.
fn server_note(s: &Strings, i: &JobInput) -> String {
    let unfinished = !matches!(
        i.state,
        StateInput::Done
            | StateInput::Cancelled
            | StateInput::Verifying
            | StateInput::Materialising
    );
    if !(i.no_parts && unfinished) {
        // Asked for help and got none: say why.
        let t = i.together.as_ref().filter(|_| unfinished);
        t.and_then(|t| t.note.clone())
            .map(|n| format!("{}.", n.trim_end_matches('.')))
            .unwrap_or_default()
    } else if crate::row::is_media(i) {
        s.t("server-no-parts-media")
    } else {
        s.t("server-no-parts")
    }
}

/// For a video or audio file that is not there yet. A torrent's come from the front anyway.
fn offers_play_early(i: &JobInput) -> bool {
    i.torrent.is_none()
        && !i.no_parts
        && !i.in_pieces
        && crate::row::is_media(i)
        && !matches!(
            i.state,
            StateInput::Done
                | StateInput::Cancelled
                | StateInput::Verifying
                | StateInput::Materialising
        )
}

/// Most files listed in the pane; the rest is a click away.
pub const FILES_SHOWN: usize = 6;

#[derive(Default)]
struct Files {
    list: Vec<FileVm>,
    more: String,
    button: Option<String>,
    summary: String,
}

/// The file list of a torrent: what is downloaded, those that come first at the top.
fn files(s: &Strings, i: &JobInput, finished: bool) -> Files {
    let Some(t) = i.torrent.as_ref().filter(|t| !t.files.is_empty()) else {
        return Files::default();
    };
    let live = finished || matches!(i.state, StateInput::Transferring);
    let mut wanted: Vec<_> = t.files.iter().filter(|f| f.selected).collect();
    wanted.sort_by(|a, b| {
        b.first
            .cmp(&a.first)
            .then_with(|| ndm_types::media::by_path(&a.path, &b.path))
    });
    let list = wanted
        .iter()
        .take(FILES_SHOWN)
        .map(|f| {
            let done = t.live.file_done.get(f.index as usize).copied().unwrap_or(0);
            let done = if finished { f.size } else { done.min(f.size) };
            FileVm {
                index: f.index,
                // The folder would push the end of the name, the part that differs, out.
                name: f.path.rsplit('/').next().unwrap_or(&f.path).to_owned(),
                size: format::size(f.size),
                percent: format::percent(done, f.size.max(1)),
                fill: if f.size == 0 {
                    1.0
                } else {
                    (done as f64 / f.size as f64) as f32
                },
                first: f.first && !finished,
                playable: live && ndm_types::media::is_playable(&f.path),
            }
        })
        .collect();
    let rest = wanted.len().saturating_sub(FILES_SHOWN);
    let bytes: u64 = wanted.iter().map(|f| f.size).sum();
    let button = match i.state {
        // Nothing to choose, or not now.
        _ if t.files.len() == 1 => None,
        StateInput::Cancelled | StateInput::Verifying | StateInput::Materialising => None,
        StateInput::Done if wanted.len() == t.files.len() => None,
        StateInput::Done => Some(s.t("pick-open-more")),
        _ => Some(s.t("pick-open")),
    };
    Files {
        list,
        more: if rest > 0 {
            s.f("pick-more-files", &[("n", rest.into())])
        } else {
            String::new()
        },
        button,
        summary: s.f(
            "details-files-summary",
            &[
                ("selected", wanted.len().into()),
                ("total", t.files.len().into()),
                ("size", format::size(bytes).into()),
            ],
        ),
    }
}

/// The list to choose from for a torrent job: files that are there cannot be unticked.
pub fn picker_of(i: &JobInput) -> Option<crate::Picker> {
    let t = i.torrent.as_ref().filter(|t| !t.files.is_empty())?;
    let there = |index: u32| i.receipt.as_ref().is_some_and(|r| r.files.contains(&index));
    Some(crate::Picker::new(
        t.files
            .iter()
            .map(|f| crate::PickFile {
                index: f.index,
                path: f.path.clone(),
                size: f.size,
                selected: f.selected || there(f.index),
                first: f.first && !there(f.index),
                there: there(f.index),
            })
            .collect(),
    ))
}

fn check_actions(i: &JobInput) -> Vec<CheckAction> {
    let Some(r) = i.receipt.as_ref() else {
        return Vec::new();
    };
    if !matches!(i.state, StateInput::Done) || i.torrent.is_some() || !i.url.starts_with("https://")
    {
        return Vec::new();
    }
    let mut v = Vec::new();
    if let Some(PublisherInput::KeyChanged { new_key_id, .. }) = r.publisher.as_ref() {
        v.push(CheckAction::TrustNewKey(new_key_id.clone()));
    }
    v.push(CheckAction::CheckAgain);
    v
}

/// "12 (3 seeds)" or "None yet".
fn peers_line(s: &Strings, t: &crate::input::TorrentInput) -> String {
    if t.live.peers == 0 {
        return peers_text(s, t);
    }
    s.f(
        "details-peers-value",
        &[
            ("peers", u64::from(t.live.peers).into()),
            ("seeds", u64::from(t.live.seeds).into()),
        ],
    )
}

/// The text for an empty selection.
pub fn empty_text(s: &Strings) -> String {
    s.t("details-empty")
}
