//! The job list model: applies snapshots and events, keeps rows in a stable order
//! with stable ids. No filtering here (see [`crate::presenter`]).

use std::collections::HashMap;

use crate::input::{Change, Input, JobInput, JobKey, ProgressInput, StateInput};
use crate::job::{Job, RowId};

/// What an input did to the model.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Rows were added or removed, or a job moved to another filter: counts and
    /// the visible list must be rebuilt.
    pub membership: bool,
    /// Anything a row or the details pane shows changed.
    pub content: bool,
    /// The event belongs to another daemon run: fetch a new snapshot and feed it in.
    pub need_snapshot: bool,
    /// State changes of existing jobs `(row, from, to)`, for notifications.
    pub transitions: Vec<(RowId, StateInput, StateInput)>,
    /// Rows that were removed `(row, key)`.
    pub removed: Vec<(RowId, JobKey)>,
}

/// All jobs, newest first.
#[derive(Debug, Default)]
pub struct ListModel {
    jobs: HashMap<RowId, Job>,
    keys: HashMap<JobKey, RowId>,
    order: Vec<RowId>,
    next_id: u64,
    cursor: Option<(String, u64)>,
}

impl ListModel {
    /// An empty model.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of jobs.
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// No jobs.
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Rows newest first.
    pub fn order(&self) -> &[RowId] {
        &self.order
    }

    /// Iterate jobs newest first.
    pub fn iter(&self) -> impl Iterator<Item = &Job> {
        self.order.iter().filter_map(|id| self.jobs.get(id))
    }

    /// One job.
    pub fn get(&self, id: RowId) -> Option<&Job> {
        self.jobs.get(&id)
    }

    /// The row of a job key.
    pub fn row_of(&self, key: &str) -> Option<RowId> {
        self.keys.get(key).copied()
    }

    /// The `(epoch, seq)` of the last event applied: where to resume the stream.
    pub fn cursor(&self) -> Option<&(String, u64)> {
        self.cursor.as_ref()
    }

    fn sort_key(&self, id: RowId) -> (i64, RowId) {
        (self.jobs.get(&id).map_or(0, |j| j.input.created_at_ms), id)
    }

    fn insert_sorted(&mut self, id: RowId) {
        let k = self.sort_key(id);
        let at = self.order.partition_point(|r| self.sort_key(*r) > k);
        self.order.insert(at, id);
    }

    fn fresh_id(&mut self) -> RowId {
        self.next_id += 1;
        RowId(self.next_id)
    }

    /// Feed one input. `Connected` and `Disconnected` are ignored here.
    pub fn apply(&mut self, input: Input) -> Applied {
        match input {
            Input::Snapshot { epoch, seq, jobs } => self.apply_snapshot(epoch, seq, jobs),
            Input::Event { epoch, seq, change } => {
                match &mut self.cursor {
                    Some((e, s)) if *e == epoch => {
                        if seq <= *s {
                            return Applied::default(); // already in the snapshot
                        }
                        *s = seq;
                    }
                    Some(_) => {
                        return Applied {
                            need_snapshot: true,
                            ..Applied::default()
                        };
                    }
                    None => self.cursor = Some((epoch, seq)),
                }
                self.apply_change(change)
            }
            Input::Connected | Input::Disconnected { .. } => Applied::default(),
        }
    }

    fn apply_snapshot(&mut self, epoch: String, seq: u64, jobs: Vec<JobInput>) -> Applied {
        let mut out = Applied {
            membership: true,
            content: true,
            ..Applied::default()
        };
        let mut seen = std::collections::HashSet::with_capacity(jobs.len());
        for input in jobs {
            seen.insert(input.key.clone());
            match self.keys.get(&input.key).copied() {
                Some(id) => {
                    if let Some(j) = self.jobs.get_mut(&id) {
                        j.input = input;
                        j.refresh();
                    }
                }
                None => {
                    let id = self.fresh_id();
                    self.keys.insert(input.key.clone(), id);
                    self.jobs.insert(id, Job::new(id, input));
                }
            }
        }
        let gone: Vec<(JobKey, RowId)> = self
            .keys
            .iter()
            .filter(|(k, _)| !seen.contains(*k))
            .map(|(k, id)| (k.clone(), *id))
            .collect();
        for (key, id) in gone {
            self.keys.remove(&key);
            self.jobs.remove(&id);
            out.removed.push((id, key));
        }
        let mut ids: Vec<RowId> = self.jobs.keys().copied().collect();
        ids.sort_by_key(|id| std::cmp::Reverse(self.sort_key(*id)));
        self.order = ids;
        self.cursor = Some((epoch, seq));
        out
    }

    fn apply_change(&mut self, change: Change) -> Applied {
        let mut out = Applied::default();
        match change {
            Change::Added(j) | Change::Changed(j) => self.upsert(*j, &mut out),
            Change::Progress(p) => self.progress(&p, &mut out),
            Change::Removed(key) => {
                if let Some(id) = self.keys.remove(&key) {
                    self.jobs.remove(&id);
                    self.order.retain(|r| *r != id);
                    out.membership = true;
                    out.content = true;
                    out.removed.push((id, key));
                }
            }
        }
        out
    }

    fn upsert(&mut self, input: JobInput, out: &mut Applied) {
        out.content = true;
        match self.keys.get(&input.key).copied() {
            Some(id) => {
                let Some(j) = self.jobs.get_mut(&id) else {
                    return;
                };
                let from = j.input.state.clone();
                let to = input.state.clone();
                if crate::job::Filter::of_state(&from) != crate::job::Filter::of_state(&to) {
                    out.membership = true;
                }
                if from != to {
                    out.transitions.push((id, from, to));
                }
                j.input = input;
                j.refresh();
            }
            None => {
                let id = self.fresh_id();
                self.keys.insert(input.key.clone(), id);
                self.jobs.insert(id, Job::new(id, input));
                self.insert_sorted(id);
                out.membership = true;
            }
        }
    }

    fn progress(&mut self, p: &ProgressInput, out: &mut Applied) {
        let Some(id) = self.keys.get(&p.key).copied() else {
            return;
        };
        let Some(j) = self.jobs.get_mut(&id) else {
            return;
        };
        let i = &mut j.input;
        let transferring = matches!(i.state, StateInput::Transferring);
        let name_known = !i.filename.is_empty();
        i.bytes_done = p.bytes_done;
        if p.size.is_some() {
            i.size = p.size;
        }
        i.speed_bps = if transferring { p.speed_bps } else { 0 };
        i.parts.clone_from(&p.parts);
        if let Some(t) = &i.together {
            t.mark(&mut i.parts);
        }
        if let Some(live) = &p.torrent {
            // The file list comes with the job; progress events only carry the numbers.
            i.torrent.get_or_insert_with(Default::default).live = live.clone();
        }
        if !p.filename.is_empty() && p.filename != i.filename {
            i.filename.clone_from(&p.filename);
        }
        if !name_known && !i.filename.is_empty() {
            j.refresh();
        }
        out.content = true;
    }
}
