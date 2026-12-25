//! Time-window math (architecture §4.3: "time-window caps come from the
//! automation scheduler").
//!
//! Windows are local wall-clock spans. Every occurrence is built from a civil
//! date in an explicit zone, so daylight-saving changes need no special
//! cases: a start time that does not exist (spring forward) moves to the first
//! instant after the gap, one that happens twice (fall back) uses the first,
//! and the span is measured in real time from there.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use ndm_types::automation::TimeWindow;

/// How many days before and after today occurrences are generated for. A
/// span can run past midnight, and runs of adjacent windows are merged, so
/// the horizon is longer than a week.
const DAYS_BACK: i64 = 2;
const DAYS_AHEAD: i64 = 9;

/// Whether the union of some windows is open, and when that changes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowState {
    /// Open now, until `until` (the end of the horizon if the windows never close).
    Open {
        /// When the window closes.
        until: Timestamp,
    },
    /// Closed now; `opens` is the next start, `None` if there is none in sight.
    Closed {
        /// When the window opens next.
        opens: Option<Timestamp>,
    },
}

impl WindowState {
    /// True while open.
    pub fn is_open(&self) -> bool {
        matches!(self, WindowState::Open { .. })
    }

    /// The next time the answer changes.
    pub fn next_change(&self) -> Option<Timestamp> {
        match self {
            WindowState::Open { until } => Some(*until),
            WindowState::Closed { opens } => *opens,
        }
    }
}

/// The merged, sorted occurrences of `windows` around `now`, as half-open
/// `[start, end)` instants.
pub fn occurrences(
    windows: &[TimeWindow],
    tz: &TimeZone,
    now: Timestamp,
) -> Vec<(Timestamp, Timestamp)> {
    let today = tz.to_datetime(now).date();
    let mut spans: Vec<(Timestamp, Timestamp)> = Vec::new();
    for offset in -DAYS_BACK..=DAYS_AHEAD {
        let Some(date) = add_days(today, offset) else {
            continue;
        };
        let iso = date.weekday().to_monday_one_offset();
        for w in windows {
            if !w.days.contains_iso(iso as u8) {
                continue;
            }
            if let Some(span) = occurrence(w, date, tz) {
                spans.push(span);
            }
        }
    }
    spans.sort();
    let mut merged: Vec<(Timestamp, Timestamp)> = Vec::new();
    for (s, e) in spans {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

fn add_days(d: Date, n: i64) -> Option<Date> {
    d.checked_add(jiff::Span::new().days(n)).ok()
}

/// The occurrence of `w` that starts on civil `date`.
fn occurrence(w: &TimeWindow, date: Date, tz: &TimeZone) -> Option<(Timestamp, Timestamp)> {
    let at = |d: Date, minutes: u16| {
        tz.to_timestamp(d.at((minutes / 60) as i8, (minutes % 60) as i8, 0, 0))
            .ok()
    };
    let start = at(date, w.start_min)?;
    let end_date = if w.end_min > w.start_min {
        date
    } else {
        add_days(date, 1)?
    };
    let mut end = at(end_date, w.end_min)?;
    if end <= start {
        // A gap can pull both ends to the same instant; keep the span non-empty.
        end = start.checked_add(SignedDuration::from_secs(60)).ok()?;
    }
    Some((start, end))
}

/// The next time the local clock shows `minutes` after midnight, strictly
/// after `now`: today's if it is still ahead, else tomorrow's. A time that does
/// not exist that day (spring forward) is the first instant after the gap.
pub fn next_clock_time(minutes: u16, tz: &TimeZone, now: Timestamp) -> Option<Timestamp> {
    let today = tz.to_datetime(now).date();
    (0..=2).find_map(|d| {
        let date = add_days(today, d)?;
        let ts = tz
            .to_timestamp(date.at((minutes / 60) as i8, (minutes % 60) as i8, 0, 0))
            .ok()?;
        (ts > now).then_some(ts)
    })
}

/// Whether the windows are open at `now`.
pub fn state(windows: &[TimeWindow], tz: &TimeZone, now: Timestamp) -> WindowState {
    let spans = occurrences(windows, tz, now);
    for (s, e) in &spans {
        if *s <= now && now < *e {
            return WindowState::Open { until: *e };
        }
    }
    WindowState::Closed {
        opens: spans.iter().map(|(s, _)| *s).find(|s| *s > now),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndm_types::automation::Weekdays;

    fn tz(name: &str) -> TimeZone {
        TimeZone::get(name).expect("time zone database")
    }

    fn at(zone: &TimeZone, s: &str) -> Timestamp {
        zone.to_timestamp(s.parse::<jiff::civil::DateTime>().unwrap())
            .unwrap()
    }

    fn win(days: Weekdays, from: u16, to: u16) -> TimeWindow {
        TimeWindow {
            days,
            start_min: from,
            end_min: to,
        }
    }

    const NIGHT: (u16, u16) = (60, 7 * 60); // 01:00-07:00

    #[test]
    fn weekday_night_window() {
        let z = tz("Europe/Berlin");
        let w = [win(Weekdays::WEEKDAYS, NIGHT.0, NIGHT.1)];
        // 2026-03-02 is a Monday.
        let s = state(&w, &z, at(&z, "2026-03-02T00:30:00"));
        assert_eq!(
            s,
            WindowState::Closed {
                opens: Some(at(&z, "2026-03-02T01:00:00"))
            }
        );
        let s = state(&w, &z, at(&z, "2026-03-02T03:00:00"));
        assert_eq!(
            s,
            WindowState::Open {
                until: at(&z, "2026-03-02T07:00:00")
            }
        );
        // Friday evening: the next opening is Monday 01:00 (Sat and Sun are out).
        let s = state(&w, &z, at(&z, "2026-03-06T22:00:00"));
        assert_eq!(s.next_change(), Some(at(&z, "2026-03-09T01:00:00")));
        // The end is exclusive.
        assert!(!state(&w, &z, at(&z, "2026-03-02T07:00:00")).is_open());
        assert!(state(&w, &z, at(&z, "2026-03-02T01:00:00")).is_open());
    }

    #[test]
    fn across_midnight_belongs_to_the_start_day() {
        let z = tz("Europe/Berlin");
        // Fridays 22:00-02:00.
        let w = [win(Weekdays::parse("fri").unwrap(), 22 * 60, 2 * 60)];
        // Saturday 01:00 is still Friday's window.
        let s = state(&w, &z, at(&z, "2026-03-07T01:00:00"));
        assert_eq!(
            s,
            WindowState::Open {
                until: at(&z, "2026-03-07T02:00:00")
            }
        );
        // Friday 01:00 is not (that would be Thursday's, which is not listed).
        assert!(!state(&w, &z, at(&z, "2026-03-06T01:00:00")).is_open());
        // Sunday 01:00: closed.
        assert!(!state(&w, &z, at(&z, "2026-03-08T01:00:00")).is_open());
    }

    #[test]
    fn whole_day_when_start_equals_end_and_runs_merge() {
        let z = tz("UTC");
        let w = [win(Weekdays::ALL, 0, 0)];
        assert!(state(&w, &z, at(&z, "2026-05-05T12:00:00")).is_open());
        // Daily 00:00-00:00 merges into one long run; it never "closes" within the horizon.
        let WindowState::Open { until } = state(&w, &z, at(&z, "2026-05-05T12:00:00")) else {
            panic!("open")
        };
        assert!(until > at(&z, "2026-05-12T00:00:00"));
    }

    #[test]
    fn several_windows_union() {
        let z = tz("UTC");
        let w = [
            win(Weekdays::ALL, 60, 120),
            win(Weekdays::ALL, 120, 180), // adjacent: merges
        ];
        let s = state(&w, &z, at(&z, "2026-05-05T01:30:00"));
        assert_eq!(
            s,
            WindowState::Open {
                until: at(&z, "2026-05-05T03:00:00")
            }
        );
    }

    #[test]
    fn no_windows_means_closed_forever() {
        let z = tz("UTC");
        assert_eq!(
            state(&[], &z, at(&z, "2026-05-05T01:30:00")),
            WindowState::Closed { opens: None }
        );
    }

    #[test]
    fn berlin_spring_forward_window_is_one_hour_shorter() {
        // 2026-03-29: 02:00 -> 03:00 in Europe/Berlin. A 01:00-07:00 window lasts 5 real hours.
        let z = tz("Europe/Berlin");
        let w = [win(Weekdays::ALL, NIGHT.0, NIGHT.1)];
        let WindowState::Open { until } = state(&w, &z, at(&z, "2026-03-29T01:30:00")) else {
            panic!("open at 01:30")
        };
        assert_eq!(until, at(&z, "2026-03-29T07:00:00"));
        let start = at(&z, "2026-03-29T01:00:00");
        assert_eq!(until.duration_since(start), SignedDuration::from_hours(5));
        // The normal days are six hours.
        let s = at(&z, "2026-03-28T01:00:00");
        let e = at(&z, "2026-03-28T07:00:00");
        assert_eq!(e.duration_since(s), SignedDuration::from_hours(6));
    }

    #[test]
    fn berlin_start_inside_the_gap_moves_to_the_first_instant_after_it() {
        let z = tz("Europe/Berlin");
        // 02:30 does not exist on 2026-03-29; the window opens when the gap ends (03:00 local)
        // plus the 30 minutes the wall clock asked for.
        let w = [win(Weekdays::ALL, 2 * 60 + 30, 5 * 60)];
        let spans = occurrences(&w, &z, at(&z, "2026-03-29T00:10:00"));
        let day = spans
            .iter()
            .find(|(s, _)| {
                *s >= at(&z, "2026-03-29T00:00:00") && *s < at(&z, "2026-03-30T00:00:00")
            })
            .expect("an occurrence on the 29th");
        assert_eq!(day.0, at(&z, "2026-03-29T03:30:00"));
        assert_eq!(day.1, at(&z, "2026-03-29T05:00:00"));
        assert!(!state(&w, &z, at(&z, "2026-03-29T03:00:00")).is_open());
        assert!(state(&w, &z, at(&z, "2026-03-29T03:30:00")).is_open());
    }

    #[test]
    fn berlin_fall_back_window_is_one_hour_longer() {
        // 2026-10-25: 03:00 -> 02:00. A 01:00-07:00 window lasts 7 real hours.
        let z = tz("Europe/Berlin");
        let w = [win(Weekdays::ALL, NIGHT.0, NIGHT.1)];
        let WindowState::Open { until } = state(&w, &z, at(&z, "2026-10-25T01:30:00")) else {
            panic!("open")
        };
        let start = at(&z, "2026-10-25T01:00:00");
        assert_eq!(until.duration_since(start), SignedDuration::from_hours(7));
    }

    #[test]
    fn new_york_transitions() {
        let z = tz("America/New_York");
        let w = [win(Weekdays::ALL, NIGHT.0, NIGHT.1)];
        // 2026-03-08: 02:00 -> 03:00.
        let s = at(&z, "2026-03-08T01:00:00");
        let WindowState::Open { until } = state(&w, &z, s) else {
            panic!("open")
        };
        assert_eq!(until.duration_since(s), SignedDuration::from_hours(5));
        // 2026-11-01: 02:00 -> 01:00 (01:00-02:00 happens twice; the first is used).
        let s = at(&z, "2026-11-01T01:00:00");
        let WindowState::Open { until } = state(&w, &z, s) else {
            panic!("open")
        };
        assert_eq!(until.duration_since(s), SignedDuration::from_hours(7));
    }

    #[test]
    fn across_midnight_over_a_transition_night() {
        // Saturday 22:00 to Sunday 06:00, across the Berlin spring-forward night.
        let z = tz("Europe/Berlin");
        let w = [win(Weekdays::parse("sat").unwrap(), 22 * 60, 6 * 60)];
        let s = at(&z, "2026-03-28T22:00:00");
        let WindowState::Open { until } = state(&w, &z, s) else {
            panic!("open")
        };
        assert_eq!(until, at(&z, "2026-03-29T06:00:00"));
        assert_eq!(until.duration_since(s), SignedDuration::from_hours(7));
    }

    #[test]
    fn next_clock_time_is_today_or_tomorrow() {
        let z = tz("Europe/Berlin");
        let evening = at(&z, "2026-03-02T22:00:00");
        assert_eq!(
            next_clock_time(60, &z, evening),
            Some(at(&z, "2026-03-03T01:00:00"))
        );
        assert_eq!(
            next_clock_time(23 * 60, &z, evening),
            Some(at(&z, "2026-03-02T23:00:00"))
        );
        // Exactly now is not "next".
        assert_eq!(
            next_clock_time(22 * 60, &z, evening),
            Some(at(&z, "2026-03-03T22:00:00"))
        );
        // 02:30 does not exist on 2026-03-29: it becomes 03:30.
        let before = at(&z, "2026-03-29T00:10:00");
        assert_eq!(
            next_clock_time(150, &z, before),
            Some(at(&z, "2026-03-29T03:30:00"))
        );
    }

    #[test]
    fn a_window_in_another_zone_uses_that_zones_clock() {
        let berlin = tz("Europe/Berlin");
        let tokyo = tz("Asia/Tokyo");
        let w = [win(Weekdays::ALL, NIGHT.0, NIGHT.1)];
        let now = at(&berlin, "2026-03-02T03:00:00"); // 11:00 in Tokyo
        assert!(state(&w, &berlin, now).is_open());
        assert!(!state(&w, &tokyo, now).is_open());
    }
}
