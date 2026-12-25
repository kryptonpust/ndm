//! One job as the list model keeps it, with the few derived values the lists need.

use crate::input::{JobInput, StateInput};
use crate::text;

/// Stable identity of a row: assigned once per job, never reused, never changes
/// while the job exists (also across a resync). UIs key their elements by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RowId(pub u64);

/// The sidebar filters. Every state belongs to exactly one filter other than `All`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Filter {
    /// Everything.
    All,
    /// Looking up, transferring, checking or saving.
    Downloading,
    /// In line, or waiting for a condition.
    Waiting,
    /// Paused or cancelled by the person (both can be resumed).
    Paused,
    /// Failed for good.
    Failed,
    /// Finished.
    Done,
}

impl Filter {
    /// All filters, in sidebar order.
    pub const ALL: [Filter; 6] = [
        Filter::All,
        Filter::Downloading,
        Filter::Waiting,
        Filter::Paused,
        Filter::Failed,
        Filter::Done,
    ];

    /// Position in [`Filter::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }

    /// Message id of the sidebar label.
    pub fn label_id(self) -> &'static str {
        match self {
            Filter::All => "filter-all",
            Filter::Downloading => "filter-downloading",
            Filter::Waiting => "filter-waiting",
            Filter::Paused => "filter-paused",
            Filter::Failed => "filter-failed",
            Filter::Done => "filter-done",
        }
    }

    /// The one filter (never `All`) a state belongs to.
    pub fn of_state(s: &StateInput) -> Filter {
        match s {
            StateInput::Resolving
            | StateInput::Transferring
            | StateInput::Verifying
            | StateInput::Materialising => Filter::Downloading,
            StateInput::Queued | StateInput::Waiting(_) => Filter::Waiting,
            StateInput::Paused | StateInput::Cancelled => Filter::Paused,
            StateInput::Failed { .. } => Filter::Failed,
            StateInput::Done => Filter::Done,
        }
    }

    /// Does a job in `state` show up under this filter?
    pub fn matches(self, s: &StateInput) -> bool {
        self == Filter::All || self == Filter::of_state(s)
    }
}

/// A job plus derived values.
#[derive(Debug, Clone)]
pub struct Job {
    /// Stable row identity.
    pub id: RowId,
    /// What the daemon told us (progress folded in).
    pub input: JobInput,
    name: String,
    host: String,
    /// Lower-case text the search looks in.
    haystack: String,
}

impl Job {
    pub(crate) fn new(id: RowId, input: JobInput) -> Self {
        let mut j = Self {
            id,
            input,
            name: String::new(),
            host: String::new(),
            haystack: String::new(),
        };
        j.refresh();
        j
    }

    /// Recompute the derived values after `input` changed.
    pub(crate) fn refresh(&mut self) {
        let i = &self.input;
        self.host = text::host(&i.url).unwrap_or_default();
        self.name = if !i.filename.is_empty() {
            i.filename.clone()
        } else if let Some(n) = text::magnet_name(&i.url) {
            n
        } else if let Some(n) = text::file_name(&i.url) {
            n
        } else if !self.host.is_empty() {
            self.host.clone()
        } else {
            i.url.clone()
        };
        self.haystack = format!("{}\n{}", self.name, self.host).to_lowercase();
    }

    /// The name shown: the file name, or what the link suggests until it is known.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Host of the link.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The filter this job is counted under.
    pub fn filter(&self) -> Filter {
        Filter::of_state(&self.input.state)
    }

    /// Does the search text (already lower-cased, trimmed) match? Every word must be found.
    pub fn matches_query(&self, query_lower: &str) -> bool {
        query_lower
            .split_whitespace()
            .all(|w| self.haystack.contains(w))
    }
}
