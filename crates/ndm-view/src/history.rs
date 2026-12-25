//! The History page: finished, failed and cancelled downloads, newest first,
//! grouped by day. It is a view over the jobs the app already holds (the daemon
//! keeps every job until the person removes it), so it needs no API of its own.

use crate::format::{self, LocalTime};
use crate::input::{JobKey, StateInput};
use crate::job::{Job, RowId};
use crate::row::{ViewCtx, fail_text};
use crate::strings::Strings;

/// Which outcomes are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryFilter {
    /// Everything that ended.
    #[default]
    All,
    /// Finished.
    Done,
    /// Failed.
    Failed,
    /// Cancelled by the person.
    Cancelled,
}

impl HistoryFilter {
    /// In chip order.
    pub const ALL: [HistoryFilter; 4] = [
        HistoryFilter::All,
        HistoryFilter::Done,
        HistoryFilter::Failed,
        HistoryFilter::Cancelled,
    ];

    /// Message id of the chip's label.
    pub fn label_id(self) -> &'static str {
        match self {
            HistoryFilter::All => "history-filter-all",
            HistoryFilter::Done => "history-filter-done",
            HistoryFilter::Failed => "history-filter-failed",
            HistoryFilter::Cancelled => "history-filter-cancelled",
        }
    }

    fn matches(self, s: &StateInput) -> bool {
        match self {
            HistoryFilter::All => s.is_final(),
            HistoryFilter::Done => matches!(s, StateInput::Done),
            HistoryFilter::Failed => matches!(s, StateInput::Failed { .. }),
            HistoryFilter::Cancelled => matches!(s, StateInput::Cancelled),
        }
    }
}

/// What a history row's buttons do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryAction {
    /// Open the file.
    Open,
    /// Show it in the file manager.
    ShowInFolder,
    /// Copy the link.
    CopyLink,
    /// Download the same link into the same folder again.
    DownloadAgain,
    /// Run the file checks again (`POST /jobs/{id}/verify`).
    CheckAgain,
    /// Forget the entry (never the file of a finished download).
    Remove,
}

impl HistoryAction {
    /// Message id of the label.
    pub fn label_id(self) -> &'static str {
        match self {
            HistoryAction::Open => "history-action-open",
            HistoryAction::ShowInFolder => "history-action-show",
            HistoryAction::CopyLink => "history-action-copy",
            HistoryAction::DownloadAgain => "history-action-again",
            HistoryAction::CheckAgain => "history-action-check",
            HistoryAction::Remove => "history-action-remove",
        }
    }
}

/// How it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Finished.
    Done,
    /// Failed.
    Failed,
    /// Cancelled.
    Cancelled,
}

/// One entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRow {
    /// Row identity in the list model.
    pub id: RowId,
    /// The daemon's key.
    pub key: JobKey,
    /// File name.
    pub name: String,
    /// Icon and colour of the tile.
    pub kind: crate::FileKind,
    /// "example.org · 1.2 GB · 11:08".
    pub detail: String,
    /// How it ended.
    pub outcome: Outcome,
    /// "Done", "Failed" or "Cancelled", plus the reason for a failure.
    pub outcome_text: String,
    /// Buttons, in order.
    pub actions: Vec<HistoryAction>,
    /// The finished file (empty unless done).
    pub path: String,
    /// The link to copy or download again.
    pub link: String,
    /// Folder the download went to.
    pub folder: String,
}

/// One day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryGroup {
    /// "Today", "Yesterday" or "12 Dec".
    pub title: String,
    /// Newest first.
    pub rows: Vec<HistoryRow>,
}

/// The page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryVm {
    /// "History".
    pub title: String,
    /// Chips: filter, label with count, selected.
    pub chips: Vec<(HistoryFilter, String, bool)>,
    /// The days.
    pub groups: Vec<HistoryGroup>,
    /// Entries shown.
    pub shown: usize,
    /// Entries in all (what "Clear history" removes).
    pub total: usize,
    /// What to say instead of a list.
    pub empty: Option<String>,
    /// "Clear history".
    pub clear_label: String,
    /// Keys of every entry (for "Clear history").
    pub all_keys: Vec<JobKey>,
}

fn finished_at(j: &Job) -> i64 {
    j.input
        .receipt
        .as_ref()
        .map_or(j.input.updated_at_ms, |r| r.finished_at_ms)
}

/// Build the page from the jobs the app holds.
pub fn history_vm<'a>(
    jobs: impl Iterator<Item = &'a Job>,
    filter: HistoryFilter,
    query: &str,
    s: &Strings,
    ctx: &ViewCtx,
) -> HistoryVm {
    let q = query.trim().to_lowercase();
    let mut ended: Vec<&Job> = jobs.filter(|j| j.input.state.is_final()).collect();
    ended.sort_by_key(|j| std::cmp::Reverse((finished_at(j), j.id)));
    let total = ended.len();
    let count = |f: HistoryFilter| ended.iter().filter(|j| f.matches(&j.input.state)).count();
    let chips = HistoryFilter::ALL
        .iter()
        .map(|&f| {
            (
                f,
                s.f(f.label_id(), &[("count", format::count(count(f)).into())]),
                f == filter,
            )
        })
        .collect();
    let today = LocalTime::new(ctx.now_ms, ctx.utc_offset_min).day;
    let mut groups: Vec<(i64, HistoryGroup)> = Vec::new();
    let mut shown = 0;
    for j in ended
        .iter()
        .filter(|j| filter.matches(&j.input.state) && (q.is_empty() || j.matches_query(&q)))
    {
        let at = LocalTime::new(finished_at(j), ctx.utc_offset_min);
        let row = row_of(j, at, s);
        shown += 1;
        match groups.last_mut() {
            Some((d, g)) if *d == at.day => g.rows.push(row),
            _ => {
                let title = match today - at.day {
                    0 => s.t("history-today"),
                    1 => s.t("history-yesterday"),
                    _ => at.short_date(),
                };
                groups.push((
                    at.day,
                    HistoryGroup {
                        title,
                        rows: vec![row],
                    },
                ));
            }
        }
    }
    let empty = (shown == 0).then(|| {
        if total == 0 {
            s.t("history-empty")
        } else {
            s.t("history-empty-filter")
        }
    });
    HistoryVm {
        title: s.t("history-title"),
        chips,
        groups: groups.into_iter().map(|(_, g)| g).collect(),
        shown,
        total,
        empty,
        clear_label: s.t("history-clear"),
        all_keys: ended.iter().map(|j| j.input.key.clone()).collect(),
    }
}

fn row_of(j: &Job, at: LocalTime, s: &Strings) -> HistoryRow {
    let i = &j.input;
    let (outcome, outcome_text) = match &i.state {
        StateInput::Done => (Outcome::Done, s.t("history-outcome-done")),
        StateInput::Failed { class, message } => (
            Outcome::Failed,
            s.f(
                "history-outcome-failed",
                &[("reason", fail_text(s, *class, message).into())],
            ),
        ),
        _ => (Outcome::Cancelled, s.t("history-outcome-cancelled")),
    };
    let size = i
        .receipt
        .as_ref()
        .map(|r| r.size)
        .or(i.size)
        .filter(|n| *n > 0)
        .map(format::size);
    let mut parts: Vec<String> = Vec::new();
    if !j.host().is_empty() {
        parts.push(j.host().to_owned());
    }
    if outcome == Outcome::Done
        && let Some(sz) = size
    {
        parts.push(sz);
    }
    parts.push(at.clock());
    let can_link = i.url.starts_with("http://")
        || i.url.starts_with("https://")
        || i.url.to_ascii_lowercase().starts_with("magnet:");
    let mut actions = Vec::new();
    if outcome == Outcome::Done {
        actions.push(HistoryAction::Open);
        actions.push(HistoryAction::ShowInFolder);
    }
    if can_link {
        actions.push(HistoryAction::CopyLink);
        actions.push(HistoryAction::DownloadAgain);
    }
    if outcome == Outcome::Done && i.torrent.is_none() {
        actions.push(HistoryAction::CheckAgain);
    }
    actions.push(HistoryAction::Remove);
    HistoryRow {
        id: j.id,
        key: i.key.clone(),
        name: j.name().to_owned(),
        kind: crate::FileKind::of_job(i, j.name()),
        detail: parts.join(" \u{b7} "),
        outcome,
        outcome_text,
        actions,
        path: i
            .receipt
            .as_ref()
            .map(|r| r.path.clone())
            .unwrap_or_default(),
        link: if can_link {
            i.url.clone()
        } else {
            String::new()
        },
        folder: i.dest_dir.clone(),
    }
}
