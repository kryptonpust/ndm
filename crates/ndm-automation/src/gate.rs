//! The gate: may a job start now? Pure; the service feeds it the clock, the
//! windows and the latest [`Sample`] and acts on the answer.
//!
//! Several things can hold a job back at once; one reason is shown, in this
//! order: its start time, the window, the network, the power.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use ndm_types::automation::{
    JobAutomation, JobWindow, TimeWindow, WAIT_POWER, WAIT_UNMETERED, wait_start_at, wait_window,
};

use crate::conditions::Sample;
use crate::window::{self, WindowState};

/// What the gate looks at besides the job.
#[derive(Debug, Clone, Copy)]
pub struct Env<'a> {
    /// Now.
    pub now: Timestamp,
    /// The person's time zone.
    pub tz: &'a TimeZone,
    /// The global download window(s).
    pub windows: &'a [TimeWindow],
    /// The latest reading of the computer.
    pub sample: Sample,
}

/// The gate's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The job may run.
    Go,
    /// The job waits. `reason` is a `Waiting` code from
    /// [`ndm_types::automation`]; `until_ms` is when it is worth looking again
    /// (a time, not a promise: conditions can change earlier).
    Wait {
        /// The `Waiting(...)` reason code.
        reason: String,
        /// The time the wait ends at the earliest, if it is known.
        until_ms: Option<i64>,
    },
}

/// Decide for one job. `overridden` (the person pressed Resume or "Start now")
/// skips the gate for this job.
pub fn evaluate(auto: &JobAutomation, overridden: bool, env: &Env<'_>) -> Verdict {
    if overridden || auto.is_empty() {
        return Verdict::Go;
    }
    let now_ms = env.now.as_millisecond();
    if let Some(at) = auto.start_at_ms
        && now_ms < at
    {
        return Verdict::Wait {
            reason: wait_start_at(at),
            until_ms: Some(at),
        };
    }
    let own;
    let windows: &[TimeWindow] = match &auto.window {
        JobWindow::None => &[],
        JobWindow::Global => env.windows,
        JobWindow::Custom(w) => {
            own = [*w];
            &own
        }
    };
    // "In the download window" with no window defined never blocks.
    if !windows.is_empty()
        && let WindowState::Closed { opens: Some(t) } = window::state(windows, env.tz, env.now)
    {
        let ms = t.as_millisecond();
        return Verdict::Wait {
            reason: wait_window(ms),
            until_ms: Some(ms),
        };
    }
    if auto.unmetered && env.sample.metered == Some(true) {
        return Verdict::Wait {
            reason: WAIT_UNMETERED.into(),
            until_ms: None,
        };
    }
    if auto.on_power && env.sample.on_battery == Some(true) {
        return Verdict::Wait {
            reason: WAIT_POWER.into(),
            until_ms: None,
        };
    }
    Verdict::Go
}

/// The tightest cap among the global windows that are open now, if any.
pub fn cap_now(
    windows: &[(TimeWindow, Option<u64>)],
    tz: &TimeZone,
    now: Timestamp,
) -> Option<u64> {
    windows
        .iter()
        .filter(|(w, cap)| cap.is_some() && window::state(&[*w], tz, now).is_open())
        .filter_map(|(_, cap)| *cap)
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndm_types::automation::Weekdays;

    fn berlin() -> TimeZone {
        TimeZone::get("Europe/Berlin").unwrap()
    }

    fn ts(s: &str) -> Timestamp {
        berlin()
            .to_timestamp(s.parse::<jiff::civil::DateTime>().unwrap())
            .unwrap()
    }

    const NIGHT: TimeWindow = TimeWindow {
        days: Weekdays::ALL,
        start_min: 60,
        end_min: 420,
    };

    fn env<'a>(tz: &'a TimeZone, now: &str, sample: Sample, w: &'a [TimeWindow]) -> Env<'a> {
        Env {
            now: ts(now),
            tz,
            windows: w,
            sample,
        }
    }

    #[test]
    fn an_empty_automation_always_goes() {
        let tz = berlin();
        let e = env(
            &tz,
            "2026-03-02T12:00:00",
            Sample {
                metered: Some(true),
                on_battery: Some(true),
                battery_percent: None,
            },
            &[],
        );
        assert_eq!(evaluate(&JobAutomation::default(), false, &e), Verdict::Go);
    }

    #[test]
    fn start_at_waits_then_goes() {
        let tz = berlin();
        let at = ts("2026-03-03T01:00:00").as_millisecond();
        let a = JobAutomation {
            start_at_ms: Some(at),
            ..JobAutomation::default()
        };
        let before = env(&tz, "2026-03-02T23:00:00", Sample::default(), &[]);
        assert_eq!(
            evaluate(&a, false, &before),
            Verdict::Wait {
                reason: wait_start_at(at),
                until_ms: Some(at)
            }
        );
        let after = env(&tz, "2026-03-03T01:00:00", Sample::default(), &[]);
        assert_eq!(evaluate(&a, false, &after), Verdict::Go);
    }

    #[test]
    fn global_window_gates_only_jobs_that_ask() {
        let tz = berlin();
        let w = [NIGHT];
        let e = env(&tz, "2026-03-02T12:00:00", Sample::default(), &w);
        let asks = JobAutomation {
            window: JobWindow::Global,
            ..JobAutomation::default()
        };
        let opens = ts("2026-03-03T01:00:00").as_millisecond();
        assert_eq!(
            evaluate(&asks, false, &e),
            Verdict::Wait {
                reason: wait_window(opens),
                until_ms: Some(opens)
            }
        );
        assert_eq!(evaluate(&JobAutomation::default(), false, &e), Verdict::Go);
        let inside = env(&tz, "2026-03-02T03:00:00", Sample::default(), &w);
        assert_eq!(evaluate(&asks, false, &inside), Verdict::Go);
    }

    #[test]
    fn global_window_without_windows_never_blocks() {
        let tz = berlin();
        let e = env(&tz, "2026-03-02T12:00:00", Sample::default(), &[]);
        let asks = JobAutomation {
            window: JobWindow::Global,
            ..JobAutomation::default()
        };
        assert_eq!(evaluate(&asks, false, &e), Verdict::Go);
    }

    #[test]
    fn a_custom_window_is_the_jobs_own() {
        let tz = berlin();
        let e = env(&tz, "2026-03-02T12:00:00", Sample::default(), &[]);
        let a = JobAutomation {
            window: JobWindow::Custom(NIGHT),
            ..JobAutomation::default()
        };
        assert!(matches!(evaluate(&a, false, &e), Verdict::Wait { .. }));
    }

    #[test]
    fn conditions_wait_and_clear() {
        let tz = berlin();
        let a = JobAutomation {
            unmetered: true,
            on_power: true,
            ..JobAutomation::default()
        };
        let mut s = Sample {
            metered: Some(true),
            on_battery: Some(true),
            battery_percent: None,
        };
        let wait = |s: Sample| evaluate(&a, false, &env(&tz, "2026-03-02T12:00:00", s, &[]));
        // The network is named first.
        assert_eq!(
            wait(s),
            Verdict::Wait {
                reason: WAIT_UNMETERED.into(),
                until_ms: None
            }
        );
        s.metered = Some(false);
        assert_eq!(
            wait(s),
            Verdict::Wait {
                reason: WAIT_POWER.into(),
                until_ms: None
            }
        );
        s.on_battery = Some(false);
        assert_eq!(wait(s), Verdict::Go);
    }

    #[test]
    fn unknown_readings_count_as_satisfied() {
        let tz = berlin();
        let a = JobAutomation {
            unmetered: true,
            on_power: true,
            ..JobAutomation::default()
        };
        let e = env(&tz, "2026-03-02T12:00:00", Sample::default(), &[]);
        assert_eq!(evaluate(&a, false, &e), Verdict::Go);
    }

    #[test]
    fn override_skips_everything() {
        let tz = berlin();
        let a = JobAutomation {
            start_at_ms: Some(ts("2030-01-01T00:00:00").as_millisecond()),
            window: JobWindow::Custom(NIGHT),
            unmetered: true,
            on_power: true,
        };
        let e = env(
            &tz,
            "2026-03-02T12:00:00",
            Sample {
                metered: Some(true),
                on_battery: Some(true),
                battery_percent: None,
            },
            &[],
        );
        assert!(matches!(evaluate(&a, false, &e), Verdict::Wait { .. }));
        assert_eq!(evaluate(&a, true, &e), Verdict::Go);
    }

    #[test]
    fn caps_apply_only_while_their_window_is_open() {
        let tz = berlin();
        let defs = [(NIGHT, Some(500_000)), (NIGHT, Some(200_000))];
        assert_eq!(
            cap_now(&defs, &tz, ts("2026-03-02T03:00:00")),
            Some(200_000)
        );
        assert_eq!(cap_now(&defs, &tz, ts("2026-03-02T12:00:00")), None);
        assert_eq!(
            cap_now(&[(NIGHT, None)], &tz, ts("2026-03-02T03:00:00")),
            None
        );
    }
}
