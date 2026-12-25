//! Automation data (M1 item 6): time windows, per-job schedule and
//! conditions, watch folders. Pure data; the logic lives in `ndm-automation`.
//!
//! Times are minutes since local midnight and unix milliseconds, so this
//! crate needs no time library. A job that must not run yet is parked in
//! [`crate::JobState::Waiting`] with one of the reason codes below.

use serde::{Deserialize, Serialize};

use crate::error::TypesError;

/// `Waiting` reason: the job's "start at" time has not come. Spelled
/// `start_at:<unix ms>` (see [`wait_start_at`]).
pub const WAIT_START_AT: &str = "start_at";
/// `Waiting` reason: outside the download window. Spelled `window:<unix ms>`
/// with the time the window opens next (see [`wait_window`]).
pub const WAIT_WINDOW: &str = "window";
/// `Waiting` reason: the job wants an unmetered network and this one is metered.
pub const WAIT_UNMETERED: &str = "unmetered_network";
/// `Waiting` reason: the job wants mains power and the computer is on battery.
pub const WAIT_POWER: &str = "power";

/// The reason code for "starts at `ms`".
pub fn wait_start_at(ms: i64) -> String {
    format!("{WAIT_START_AT}:{ms}")
}

/// The reason code for "the window opens at `ms`".
pub fn wait_window(ms: i64) -> String {
    format!("{WAIT_WINDOW}:{ms}")
}

/// If `reason` is `<code>:<unix ms>` for `code`, the time.
pub fn wait_time(reason: &str, code: &str) -> Option<i64> {
    reason.strip_prefix(code)?.strip_prefix(':')?.parse().ok()
}

/// True for the reasons the automation gate sets itself (and may lift by itself).
/// Other waits (`disk_space`, `torrent_active`) are never touched by it.
pub fn is_automation_wait(reason: &str) -> bool {
    reason == WAIT_UNMETERED
        || reason == WAIT_POWER
        || wait_time(reason, WAIT_START_AT).is_some()
        || wait_time(reason, WAIT_WINDOW).is_some()
}

/// A set of weekdays, Monday first. On the wire: `["mon", "tue", ...]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Weekdays(u8);

const DAY_NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

impl Weekdays {
    /// Every day.
    pub const ALL: Weekdays = Weekdays(0b111_1111);
    /// Monday to Friday.
    pub const WEEKDAYS: Weekdays = Weekdays(0b001_1111);
    /// Saturday and Sunday.
    pub const WEEKEND: Weekdays = Weekdays(0b110_0000);

    /// No day at all (a window like this never opens).
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether ISO weekday `iso` (1 = Monday ... 7 = Sunday) is in the set.
    pub fn contains_iso(self, iso: u8) -> bool {
        (1..=7).contains(&iso) && self.0 & (1 << (iso - 1)) != 0
    }

    /// Add ISO weekday `iso` (1..=7); others are ignored.
    #[must_use]
    pub fn with_iso(self, iso: u8) -> Self {
        if (1..=7).contains(&iso) {
            Self(self.0 | (1 << (iso - 1)))
        } else {
            self
        }
    }

    /// The names of the days in the set, Monday first (`mon`, `tue`, ...).
    pub fn names(self) -> Vec<&'static str> {
        (0..7)
            .filter(|i| self.0 & (1 << i) != 0)
            .map(|i| DAY_NAMES[i])
            .collect()
    }

    /// Parse `daily`, `weekdays`, `weekends`, one day (`mon`) or a list or
    /// range (`mon,wed,fri`, `mon-fri`, `fri-mon`). Case-insensitive; the first
    /// three letters of a day name are enough.
    pub fn parse(text: &str) -> Result<Self, TypesError> {
        let t = text.trim().to_ascii_lowercase();
        match t.as_str() {
            "" => return Err(TypesError::InvalidValue("no days given".into())),
            "daily" | "every day" | "all" => return Ok(Self::ALL),
            "weekdays" => return Ok(Self::WEEKDAYS),
            "weekends" | "weekend" => return Ok(Self::WEEKEND),
            _ => {}
        }
        let day = |s: &str| -> Result<u8, TypesError> {
            let s = s.trim();
            s.get(..3)
                .and_then(|p| DAY_NAMES.iter().position(|d| *d == p))
                .map(|i| i as u8 + 1)
                .ok_or_else(|| TypesError::InvalidValue(format!("{s:?} is not a weekday")))
        };
        let mut set = Self::default();
        for part in t.split(',') {
            if let Some((a, b)) = part.split_once('-') {
                let (a, b) = (day(a)?, day(b)?);
                let mut d = a;
                loop {
                    set = set.with_iso(d);
                    if d == b {
                        break;
                    }
                    d = d % 7 + 1;
                }
            } else {
                set = set.with_iso(day(part)?);
            }
        }
        Ok(set)
    }
}

impl Serialize for Weekdays {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.names().serialize(s)
    }
}

impl<'de> Deserialize<'de> for Weekdays {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let names = Vec::<String>::deserialize(d)?;
        let mut set = Weekdays::default();
        for n in names {
            let i = DAY_NAMES
                .iter()
                .position(|d| *d == n.to_ascii_lowercase())
                .ok_or_else(|| serde::de::Error::custom(format!("{n:?} is not a weekday")))?;
            set = set.with_iso(i as u8 + 1);
        }
        Ok(set)
    }
}

#[cfg(feature = "openapi")]
impl utoipa::PartialSchema for Weekdays {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        <Vec<String> as utoipa::PartialSchema>::schema()
    }
}

#[cfg(feature = "openapi")]
impl utoipa::ToSchema for Weekdays {}

/// Parse `HH:MM` (24-hour) into minutes since midnight.
pub fn parse_clock(text: &str) -> Result<u16, TypesError> {
    let bad = || TypesError::InvalidValue(format!("{text:?} is not a time like 01:30"));
    let (h, m) = text.trim().split_once(':').ok_or_else(bad)?;
    let (h, m): (u16, u16) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
    if h > 23 || m > 59 {
        return Err(bad());
    }
    Ok(h * 60 + m)
}

/// `HH:MM` for minutes since midnight.
pub fn format_clock(minutes: u16) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// A recurring span of local time: on each of `days`, from `start_min` to `end_min`.
/// An end at or before the start runs into the next day (`22:00`-`02:00`),
/// and the days name the day it *starts* on. Start equal to end is the whole
/// day. Zone and daylight saving come from the computer, not from the window.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeWindow {
    /// Days the window starts on.
    pub days: Weekdays,
    /// Start, minutes since local midnight (0..1440).
    pub start_min: u16,
    /// End, minutes since local midnight (0..1440).
    pub end_min: u16,
}

impl TimeWindow {
    /// Check the bounds.
    pub fn validate(&self) -> Result<(), TypesError> {
        if self.days.is_empty() {
            return Err(TypesError::InvalidValue(
                "a window needs at least one day".into(),
            ));
        }
        if self.start_min >= 1440 || self.end_min >= 1440 {
            return Err(TypesError::InvalidValue(
                "window times must be between 00:00 and 23:59".into(),
            ));
        }
        Ok(())
    }
}

/// A download window as stored: the span plus an optional speed cap that
/// applies to the whole daemon while the window is open.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowDef {
    /// Row id.
    pub id: i64,
    /// When.
    #[serde(flatten)]
    pub window: TimeWindow,
    /// Cap on the total download speed in bytes per second while the window is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_bps: Option<u64>,
}

/// `POST /automation/windows` body.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewWindow {
    /// When.
    #[serde(flatten)]
    pub window: TimeWindow,
    /// Speed cap while the window is open (bytes per second); unset = none.
    #[serde(default)]
    pub cap_bps: Option<u64>,
}

/// Which window a job follows.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobWindow {
    /// Any time.
    #[default]
    None,
    /// Only while the global download window is open.
    Global,
    /// Only inside this job's own window.
    Custom(TimeWindow),
}

/// What keeps one job from starting yet.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobAutomation {
    /// Do not start before this time (unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_at_ms: Option<i64>,
    /// Only start inside a window.
    pub window: JobWindow,
    /// Only on an unmetered network.
    pub unmetered: bool,
    /// Only on mains power.
    pub on_power: bool,
}

impl JobAutomation {
    /// True when nothing is asked for.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Check the parts.
    pub fn validate(&self) -> Result<(), TypesError> {
        if let JobWindow::Custom(w) = &self.window {
            w.validate()?;
        }
        Ok(())
    }
}

/// The conditions new jobs get unless the request says otherwise.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConditionDefaults {
    /// New jobs wait for an unmetered network.
    pub unmetered: bool,
    /// New jobs wait for mains power.
    pub on_power: bool,
}

impl ConditionDefaults {
    /// The automation a job gets when its request has none.
    pub fn to_job(self) -> JobAutomation {
        JobAutomation {
            unmetered: self.unmetered,
            on_power: self.on_power,
            ..JobAutomation::default()
        }
    }
}

/// A folder the daemon watches for `.torrent` and link files.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchFolder {
    /// Row id.
    pub id: i64,
    /// The folder (absolute).
    pub path: String,
    /// Where downloads from this folder go; unset = the default download folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest: Option<String>,
    /// Where processed files are moved: a name inside the folder or an absolute
    /// path; unset = `done`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_dir: Option<String>,
}

/// `POST /automation/watch` body.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewWatchFolder {
    /// The folder (absolute, must exist).
    pub path: String,
    /// Where downloads go.
    #[serde(default)]
    pub dest: Option<String>,
    /// Where processed files are moved (default `done` inside the folder).
    #[serde(default)]
    pub done_dir: Option<String>,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn weekday_parsing() {
        assert_eq!(Weekdays::parse("weekdays").unwrap(), Weekdays::WEEKDAYS);
        assert_eq!(Weekdays::parse("Mon-Fri").unwrap(), Weekdays::WEEKDAYS);
        assert_eq!(Weekdays::parse("sat,sun").unwrap(), Weekdays::WEEKEND);
        let wrap = Weekdays::parse("fri-mon").unwrap();
        assert_eq!(wrap.names(), ["mon", "fri", "sat", "sun"]);
        assert!(Weekdays::parse("funday").is_err());
        assert!(Weekdays::parse("").is_err());
    }

    #[test]
    fn weekdays_serialise_as_names() {
        let json = serde_json::to_string(&Weekdays::WEEKEND).unwrap();
        assert_eq!(json, r#"["sat","sun"]"#);
        assert_eq!(
            serde_json::from_str::<Weekdays>(&json).unwrap(),
            Weekdays::WEEKEND
        );
    }

    #[test]
    fn clock_round_trip() {
        assert_eq!(parse_clock("01:30").unwrap(), 90);
        assert_eq!(parse_clock("23:59").unwrap(), 1439);
        assert!(parse_clock("24:00").is_err());
        assert!(parse_clock("1pm").is_err());
        assert_eq!(format_clock(90), "01:30");
    }

    #[test]
    fn wait_codes() {
        let r = wait_start_at(1_700_000_000_000);
        assert_eq!(wait_time(&r, WAIT_START_AT), Some(1_700_000_000_000));
        assert!(is_automation_wait(&r));
        assert!(is_automation_wait(WAIT_POWER));
        assert!(!is_automation_wait("disk_space"));
        assert!(!is_automation_wait("start_at:x"));
    }

    #[test]
    fn job_automation_json_is_compact() {
        let a = JobAutomation {
            unmetered: true,
            ..JobAutomation::default()
        };
        let v: JobAutomation = serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
        assert_eq!(v, a);
        let none: JobAutomation = serde_json::from_str("{}").unwrap();
        assert!(none.is_empty());
    }
}
