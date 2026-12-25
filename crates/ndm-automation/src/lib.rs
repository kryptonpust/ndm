//! Automation basics (M1 item 6): download windows, start-at times,
//! conditions (unmetered network, mains power) and watch folders.
//!
//! Everything here is independent of the job queue, the store and the engine:
//! the daemon feeds the pure [`gate::evaluate`] with a clock, the windows and a
//! [`conditions::Sample`], and implements [`watch::WatchHost`] for the folders.
//!
//! | Module | What |
//! |---|---|
//! | [`window`] | local-time windows over a real time zone (`jiff`), across midnight, DST-safe |
//! | [`gate`] | may this job start now? one reason in a fixed order |
//! | [`conditions`] | the `Conditions` trait, the real OS probes and a fake |
//! | [`watch`] | watch folders: debounce, settle, dedupe by hash, move to `done` |

#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod conditions;
pub mod gate;
pub mod watch;
pub mod window;

pub use conditions::{Conditions, FakeConditions, FileConditions, Sample, SystemConditions};
pub use gate::{Env, Verdict, cap_now, evaluate};
pub use jiff;
pub use jiff::tz::TimeZone;
pub use watch::{ScanReport, WatchHost, WatchOptions, WatchSpec, Watchers};
pub use window::{WindowState, next_clock_time, occurrences, state as window_state};
