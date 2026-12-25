//! Rate cap: the daemon already sends at most 4 progress events per second per
//! job, but with thousands of jobs that is still thousands of events a second.
//! The coalescer collects inputs and hands them over at most every 250 ms,
//! keeping only the newest progress of each job.

use std::collections::HashMap;

use crate::input::{Change, Input, JobKey, ProgressInput};

/// Minimum time between two flushes: 4 Hz.
pub const INTERVAL_MS: u64 = 250;

/// Collects inputs; the clock is passed in (milliseconds from any monotonic source).
#[derive(Debug, Default)]
pub struct Coalescer {
    /// Structural inputs in arrival order.
    queue: Vec<Input>,
    /// Newest progress per job, applied after the structural inputs.
    progress: HashMap<JobKey, (u64, ProgressInput, Input)>,
    arrival: u64,
    last_flush_ms: Option<u64>,
}

impl Coalescer {
    /// An empty coalescer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Anything waiting?
    pub fn has_pending(&self) -> bool {
        !self.queue.is_empty() || !self.progress.is_empty()
    }

    /// Queue an input.
    pub fn push(&mut self, input: Input) {
        self.arrival += 1;
        match &input {
            Input::Event {
                change: Change::Progress(p),
                ..
            } => {
                let key = p.key.clone();
                // Keep the event envelope of the newest one so the cursor advances.
                self.progress.insert(key, (self.arrival, p.clone(), input));
            }
            Input::Event {
                change: Change::Changed(j) | Change::Added(j),
                ..
            } => {
                // A full job view carries the newest numbers: older progress is stale.
                self.progress.remove(&j.key);
                self.queue.push(input);
            }
            Input::Event {
                change: Change::Removed(key),
                ..
            } => {
                self.progress.remove(key);
                self.queue.push(input);
            }
            Input::Snapshot { .. } => {
                // A snapshot replaces everything before it.
                self.queue.clear();
                self.progress.clear();
                self.queue.push(input);
            }
            _ => self.queue.push(input),
        }
    }

    /// Milliseconds until the next flush is allowed, `None` when nothing waits.
    pub fn due_in(&self, now_ms: u64) -> Option<u64> {
        if !self.has_pending() {
            return None;
        }
        Some(match self.last_flush_ms {
            Some(t) => (t + INTERVAL_MS).saturating_sub(now_ms),
            None => 0,
        })
    }

    /// The inputs to apply now, or `None` when nothing waits or it is too soon.
    pub fn poll(&mut self, now_ms: u64) -> Option<Vec<Input>> {
        if self.due_in(now_ms)? > 0 {
            return None;
        }
        Some(self.take(now_ms))
    }

    /// Hand over everything regardless of the clock (shutdown, tests).
    pub fn take(&mut self, now_ms: u64) -> Vec<Input> {
        self.last_flush_ms = Some(now_ms);
        let mut out = std::mem::take(&mut self.queue);
        let mut prog: Vec<(u64, ProgressInput, Input)> =
            self.progress.drain().map(|(_, v)| v).collect();
        prog.sort_by_key(|(n, _, _)| *n);
        out.extend(prog.into_iter().map(|(_, _, i)| i));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{JobInput, StateInput};

    fn progress(key: &str, done: u64, seq: u64) -> Input {
        Input::Event {
            epoch: "e".into(),
            seq,
            change: Change::Progress(ProgressInput {
                key: key.into(),
                bytes_done: done,
                size: Some(1000),
                speed_bps: 1,
                filename: String::new(),
                parts: vec![],
                torrent: None,
            }),
        }
    }

    fn job(key: &str) -> JobInput {
        JobInput {
            key: key.into(),
            state: StateInput::Queued,
            url: "https://h/f".into(),
            dest_dir: "/d".into(),
            filename: String::new(),
            size: None,
            bytes_done: 0,
            speed_bps: 0,
            parts: vec![],
            expect: None,
            receipt: None,
            created_at_ms: 1,
            updated_at_ms: 1,
            torrent: None,
            play_early: false,
            helpers: None,
            no_parts: false,
            in_pieces: false,
            together: None,
        }
    }

    fn changed(key: &str, seq: u64) -> Input {
        Input::Event {
            epoch: "e".into(),
            seq,
            change: Change::Changed(Box::new(job(key))),
        }
    }

    #[test]
    fn at_most_four_flushes_per_second_and_newest_progress_wins() {
        let mut c = Coalescer::new();
        assert_eq!(c.poll(0), None, "nothing waits");
        for n in 1..=100u64 {
            c.push(progress("a", n, n));
        }
        c.push(progress("b", 7, 101));
        let first = c.poll(0).expect("first flush is immediate");
        assert_eq!(first.len(), 2, "one progress per job");
        assert!(matches!(&first[0], Input::Event { seq: 100, .. }));
        c.push(progress("a", 200, 102));
        assert_eq!(c.poll(100), None, "too soon");
        assert_eq!(c.due_in(100), Some(150));
        assert_eq!(c.poll(249), None);
        assert_eq!(c.poll(250).map(|v| v.len()), Some(1));
        // 10 seconds of 1,000 events a second: no more than 40 flushes
        let mut flushes = 0;
        for t in 0..10_000u64 {
            c.push(progress("a", t, 1000 + t));
            if c.poll(1000 + t).is_some() {
                flushes += 1;
            }
        }
        assert!((39..=41).contains(&flushes), "{flushes} flushes");
    }

    #[test]
    fn structural_events_keep_their_order_and_beat_stale_progress() {
        let mut c = Coalescer::new();
        c.push(progress("a", 5, 1));
        c.push(changed("a", 2)); // newer than the progress above
        c.push(progress("a", 9, 3)); // newer than the change
        c.push(Input::Event {
            epoch: "e".into(),
            seq: 4,
            change: Change::Removed("z".into()),
        });
        let out = c.take(0);
        let kinds: Vec<_> = out
            .iter()
            .map(|i| match i {
                Input::Event {
                    change: Change::Changed(_),
                    ..
                } => "changed",
                Input::Event {
                    change: Change::Removed(_),
                    ..
                } => "removed",
                Input::Event {
                    change: Change::Progress(p),
                    ..
                } => {
                    assert_eq!(p.bytes_done, 9);
                    "progress"
                }
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["changed", "removed", "progress"]);
    }

    #[test]
    fn removal_drops_pending_progress_and_snapshot_drops_everything_before_it() {
        let mut c = Coalescer::new();
        c.push(progress("a", 5, 1));
        c.push(Input::Event {
            epoch: "e".into(),
            seq: 2,
            change: Change::Removed("a".into()),
        });
        assert_eq!(c.take(0).len(), 1);
        c.push(changed("a", 3));
        c.push(progress("b", 1, 4));
        c.push(Input::Snapshot {
            epoch: "f".into(),
            seq: 9,
            jobs: vec![],
        });
        let out = c.take(0);
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], Input::Snapshot { .. }));
    }
}
