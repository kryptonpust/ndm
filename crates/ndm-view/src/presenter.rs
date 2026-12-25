//! Everything a main window needs, in one place: the list model plus the
//! person's filter, search and selection, the counts, the header texts and the
//! notifications to raise. A UI feeds it [`Input`]s and asks it for view-models.

use crate::details::{DetailsVm, details_vm};
use crate::format;
use crate::input::{Input, JobKey, StateInput};
use crate::job::{Filter, Job, RowId};
use crate::model::{Applied, ListModel};
use crate::row::{Action, RowVm, ViewCtx, fail_text, row_vm, toggle_action};
use crate::strings::Strings;

/// Link to the daemon, as far as the list is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    /// Nothing heard yet.
    Connecting,
    /// Receiving events.
    Connected,
    /// The daemon cannot be reached; the client keeps trying.
    Offline,
}

/// A thing worth telling the person about while the window may be hidden.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// A download finished.
    Finished {
        /// File name.
        name: String,
        /// Folder it was saved in.
        folder: String,
    },
    /// A download failed.
    Failed {
        /// File name.
        name: String,
        /// What went wrong and the fix, in words.
        reason: String,
    },
}

/// One sidebar entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterVm {
    /// Which filter.
    pub filter: Filter,
    /// "Downloading".
    pub label: String,
    /// Number of jobs in it.
    pub count: usize,
    /// "1,204". Mono in the UI.
    pub count_text: String,
    /// The current one.
    pub selected: bool,
}

/// What the header's bulk button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bulk {
    /// Pause everything that runs or waits in line.
    Pause,
    /// Resume everything paused, waiting or cancelled.
    Resume,
}

/// The header button: "Pause all" while anything runs, else "Resume all".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkVm {
    /// What it does.
    pub action: Bulk,
    /// Its label.
    pub label: String,
    /// Nothing to pause or resume.
    pub disabled: bool,
}

/// Presentation state of the main window.
#[derive(Debug)]
pub struct Presenter {
    model: ListModel,
    strings: Strings,
    filter: Filter,
    query: String,
    query_lower: String,
    selected: Option<RowId>,
    visible: Vec<RowId>,
    counts: [usize; 6],
    speed_total: u64,
    connection: Connection,
    notices: Vec<Notice>,
    /// Bumped whenever the visible list changes (membership, order, filter, search).
    list_revision: u64,
}

impl Default for Presenter {
    fn default() -> Self {
        Self::new()
    }
}

impl Presenter {
    /// A presenter with English strings and no jobs.
    pub fn new() -> Self {
        Self::with_strings(Strings::en_us())
    }

    /// A presenter that uses an app's own strings.
    pub fn with_strings(strings: Strings) -> Self {
        Self {
            model: ListModel::new(),
            strings,
            filter: Filter::All,
            query: String::new(),
            query_lower: String::new(),
            selected: None,
            visible: Vec::new(),
            counts: [0; 6],
            speed_total: 0,
            connection: Connection::Connecting,
            notices: Vec::new(),
            list_revision: 0,
        }
    }

    /// The strings in use.
    pub fn strings(&self) -> &Strings {
        &self.strings
    }

    /// The underlying model.
    pub fn model(&self) -> &ListModel {
        &self.model
    }

    // ---- feeding -------------------------------------------------------

    /// Apply inputs. Returns `true` when the model wants a fresh snapshot
    /// (an event from another daemon run arrived).
    pub fn apply(&mut self, inputs: impl IntoIterator<Item = Input>) -> bool {
        let mut need_snapshot = false;
        let mut membership = false;
        for input in inputs {
            match &input {
                Input::Connected => self.connection = Connection::Connected,
                Input::Disconnected { .. } => self.connection = Connection::Offline,
                _ => {}
            }
            let was_snapshot = matches!(input, Input::Snapshot { .. });
            let before = self.selected_neighbour(&input);
            let applied: Applied = self.model.apply(input);
            need_snapshot |= applied.need_snapshot;
            membership |= applied.membership;
            if !was_snapshot {
                self.collect_notices(&applied);
            }
            if let Some(sel) = self.selected
                && applied.removed.iter().any(|(id, _)| *id == sel)
            {
                self.selected = before;
            }
        }
        self.rebuild(membership);
        need_snapshot
    }

    /// For a removal of the selected row: the row to select instead (the one that slides into its place).
    fn selected_neighbour(&self, input: &Input) -> Option<RowId> {
        let sel = self.selected?;
        let Input::Event {
            change: crate::input::Change::Removed(key),
            ..
        } = input
        else {
            return None;
        };
        if self.model.row_of(key) != Some(sel) {
            return None;
        }
        let ix = self.visible.iter().position(|r| *r == sel)?;
        self.visible
            .get(ix + 1)
            .or_else(|| ix.checked_sub(1).and_then(|p| self.visible.get(p)))
            .copied()
    }

    fn collect_notices(&mut self, applied: &Applied) {
        for (id, from, to) in &applied.transitions {
            if from.is_final() || !to.is_final() {
                continue;
            }
            let Some(job) = self.model.get(*id) else {
                continue;
            };
            match to {
                StateInput::Done => self.notices.push(Notice::Finished {
                    name: job.name().to_owned(),
                    folder: job
                        .input
                        .receipt
                        .as_ref()
                        .map_or_else(|| job.input.dest_dir.clone(), |r| parent_dir(&r.path)),
                }),
                StateInput::Failed { class, message } => self.notices.push(Notice::Failed {
                    name: job.name().to_owned(),
                    reason: fail_text(&self.strings, *class, message),
                }),
                _ => {}
            }
        }
    }

    /// Notifications raised since the last call.
    pub fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    fn rebuild(&mut self, membership: bool) {
        let mut speed = 0;
        for j in self.model.iter() {
            speed += j.input.speed_bps;
        }
        self.speed_total = speed;
        if !membership {
            return;
        }
        self.counts = [0; 6];
        self.visible.clear();
        let q = self.query_lower.as_str();
        for j in self.model.iter() {
            self.counts[Filter::All.index()] += 1;
            self.counts[j.filter().index()] += 1;
            if self.filter.matches(&j.input.state) && j.matches_query(q) {
                self.visible.push(j.id);
            }
        }
        self.list_revision += 1;
        if let Some(sel) = self.selected
            && self.model.get(sel).is_none()
        {
            self.selected = None;
        }
    }

    // ---- filter, search -----------------------------------------------

    /// Show only one filter.
    pub fn set_filter(&mut self, f: Filter) {
        if self.filter != f {
            self.filter = f;
            self.rebuild(true);
        }
    }

    /// The current filter.
    pub fn filter(&self) -> Filter {
        self.filter
    }

    /// Search by name or host (every word must match).
    pub fn set_query(&mut self, q: &str) {
        if self.query != q {
            q.clone_into(&mut self.query);
            self.query_lower = q.trim().to_lowercase();
            self.rebuild(true);
        }
    }

    /// The search text.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The sidebar entries with counts.
    pub fn filters(&self) -> Vec<FilterVm> {
        Filter::ALL
            .iter()
            .map(|f| FilterVm {
                filter: *f,
                label: self.strings.t(f.label_id()),
                count: self.counts[f.index()],
                count_text: format::count(self.counts[f.index()]),
                selected: *f == self.filter,
            })
            .collect()
    }

    /// Count of one filter.
    pub fn count(&self, f: Filter) -> usize {
        self.counts[f.index()]
    }

    // ---- the list -------------------------------------------------------

    /// Number of visible rows.
    pub fn visible_len(&self) -> usize {
        self.visible.len()
    }

    /// Changes whenever the visible list (not the contents of rows) changes.
    pub fn list_revision(&self) -> u64 {
        self.list_revision
    }

    /// Row id at a position of the visible list.
    pub fn id_at(&self, ix: usize) -> Option<RowId> {
        self.visible.get(ix).copied()
    }

    /// Position of a row in the visible list.
    pub fn position_of(&self, id: RowId) -> Option<usize> {
        self.visible.iter().position(|r| *r == id)
    }

    /// The row at a position, ready to draw.
    pub fn row(&self, ix: usize, ctx: &ViewCtx) -> Option<RowVm> {
        let job = self.model.get(self.id_at(ix)?)?;
        Some(row_vm(job, &self.strings, ctx))
    }

    /// The History page: ended downloads, newest first, by day.
    pub fn history(
        &self,
        filter: crate::history::HistoryFilter,
        query: &str,
        ctx: &ViewCtx,
    ) -> crate::history::HistoryVm {
        crate::history::history_vm(self.model.iter(), filter, query, &self.strings, ctx)
    }

    /// A job by row id.
    pub fn job(&self, id: RowId) -> Option<&Job> {
        self.model.get(id)
    }

    /// The daemon's key of a row (to send commands).
    pub fn key_of(&self, id: RowId) -> Option<&JobKey> {
        self.model.get(id).map(|j| &j.input.key)
    }

    /// Words for an empty list, `None` when there are rows.
    pub fn empty_text(&self) -> Option<String> {
        if !self.visible.is_empty() {
            return None;
        }
        Some(if !self.query_lower.is_empty() {
            self.strings
                .f("empty-search", &[("query", self.query.trim().into())])
        } else if self.filter == Filter::All {
            self.strings.t("empty-all")
        } else {
            self.strings.t("empty-filter")
        })
    }

    // ---- selection ------------------------------------------------------

    /// The selected row.
    pub fn selected(&self) -> Option<RowId> {
        self.selected
    }

    /// Select a row (or nothing).
    pub fn select(&mut self, id: Option<RowId>) {
        self.selected = id.filter(|i| self.model.get(*i).is_some());
    }

    /// Move the selection by `delta` rows in the visible list, clamped at both
    /// ends. With nothing selected, down selects the first row and up the last.
    /// Returns the new position.
    pub fn select_relative(&mut self, delta: isize) -> Option<usize> {
        if self.visible.is_empty() {
            return None;
        }
        let last = self.visible.len() - 1;
        let ix = match self.selected.and_then(|s| self.position_of(s)) {
            Some(cur) => cur.saturating_add_signed(delta).min(last),
            None if delta >= 0 => 0,
            None => last,
        };
        self.selected = self.visible.get(ix).copied();
        Some(ix)
    }

    /// The details pane for the selected row.
    pub fn details(&self, ctx: &ViewCtx) -> Option<DetailsVm> {
        let job = self.model.get(self.selected?)?;
        Some(details_vm(job, &self.strings, ctx))
    }

    /// What Space does to the selected row.
    pub fn toggle_action(&self) -> Option<(RowId, Action)> {
        let id = self.selected?;
        let job = self.model.get(id)?;
        Some((id, toggle_action(&job.input.state)?))
    }

    // ---- header and status ---------------------------------------------

    /// "2 downloading · 142 MB/s in total".
    pub fn summary(&self) -> String {
        let active = self.counts[Filter::Downloading.index()];
        if active == 0 {
            self.strings.t("header-summary-idle")
        } else {
            self.strings.f(
                "header-summary-active",
                &[
                    ("count", format::count(active).into()),
                    ("speed", format::speed(self.speed_total).into()),
                ],
            )
        }
    }

    /// [`Presenter::summary`] without the speed, for where that has its own place.
    pub fn summary_count(&self) -> String {
        match self.counts[Filter::Downloading.index()] {
            0 => self.strings.t("header-summary-idle"),
            n => self
                .strings
                .f("header-count", &[("count", format::count(n).into())]),
        }
    }

    /// Bytes per second of all downloads together.
    pub fn speed_total(&self) -> u64 {
        self.speed_total
    }

    /// Words about the link to the daemon, when it is not healthy.
    pub fn banner(&self) -> Option<String> {
        match self.connection {
            Connection::Connected => None,
            Connection::Connecting => Some(self.strings.t("status-connecting")),
            Connection::Offline => Some(self.strings.t("status-offline")),
        }
    }

    /// The link state.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// The header button.
    pub fn bulk(&self) -> BulkVm {
        let (pause, resume) = (self.pause_all_keys().len(), self.resume_all_keys().len());
        if pause > 0 || resume == 0 {
            BulkVm {
                action: Bulk::Pause,
                label: self.strings.t("action-pause-all"),
                // With only downloads that would start over, pressing it says why not.
                disabled: pause == 0 && self.kept_by_pause_all() == 0,
            }
        } else {
            BulkVm {
                action: Bulk::Resume,
                label: self.strings.t("action-resume-all"),
                disabled: false,
            }
        }
    }

    /// Jobs "Pause all" acts on: not those that would lose what is there.
    pub fn pause_all_keys(&self) -> Vec<JobKey> {
        self.keys_where(|i| {
            !crate::row::pause_starts_over(i)
                && matches!(
                    i.state,
                    StateInput::Queued
                        | StateInput::Resolving
                        | StateInput::Transferring
                        | StateInput::Verifying
                        | StateInput::Materialising
                )
        })
    }

    /// Running jobs that "Pause all" leaves alone.
    pub fn kept_by_pause_all(&self) -> usize {
        self.keys_where(crate::row::pause_starts_over).len()
    }

    /// What to say after "Pause all" when it left some running.
    pub fn pause_all_note(&self) -> Option<String> {
        let n = self.kept_by_pause_all();
        (n > 0).then(|| self.strings.f("pause-all-kept", &[("n", n.into())]))
    }

    /// Jobs "Resume all" acts on.
    pub fn resume_all_keys(&self) -> Vec<JobKey> {
        self.keys_where(|i| {
            match &i.state {
                // A schedule or a condition is on purpose: "Resume all" leaves it to its row.
                StateInput::Waiting(why) => !crate::input::is_automation_wait(why),
                StateInput::Paused | StateInput::Cancelled => true,
                _ => false,
            }
        })
    }

    fn keys_where(&self, f: impl Fn(&crate::JobInput) -> bool) -> Vec<JobKey> {
        self.model
            .iter()
            .filter(|j| f(&j.input))
            .map(|j| j.input.key.clone())
            .collect()
    }

    /// Text for the tray tooltip.
    pub fn tray_tooltip(&self) -> String {
        format!("NDM \u{b7} {}", self.summary())
    }
}

fn parent_dir(path: &str) -> String {
    path.rsplit_once(['/', '\\'])
        .map_or_else(String::new, |(d, _)| d.to_owned())
}
