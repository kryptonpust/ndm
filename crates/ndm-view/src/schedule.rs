//! Automation in the UI: the "When" part of the add dialog and the text of
//! the Automation page. Pure; the app turns the records into daemon calls.

use crate::format::{self, LocalTime};
use crate::row::ViewCtx;
use crate::strings::Strings;

/// When the download starts, as the add dialog offers it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum When {
    /// Right away.
    #[default]
    Now,
    /// At the time typed in the field (the next time the clock shows it).
    At,
    /// Whenever the download window is open.
    Window,
}

/// The "When" section of the add dialog and its two checkboxes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Schedule {
    when: When,
    at_text: String,
    unmetered: bool,
    on_power: bool,
}

/// What the add dialog asks of the daemon besides the download itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScheduleRequest {
    /// Start at this local time (minutes after midnight): the next time the clock shows it.
    pub at_minutes: Option<u16>,
    /// Run only inside the download window.
    pub in_window: bool,
    /// Only on an unmetered network.
    pub unmetered: bool,
    /// Only on mains power.
    pub on_power: bool,
}

/// Hours and minutes, `1:30` or `01:30` (24-hour), as minutes after midnight.
pub fn parse_clock(text: &str) -> Option<u16> {
    let (h, m) = text.trim().split_once(':')?;
    if m.len() != 2 {
        return None;
    }
    let (h, m): (u16, u16) = (h.trim().parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

impl Schedule {
    /// Start from the conditions new downloads get by default.
    pub fn with_defaults(unmetered: bool, on_power: bool) -> Self {
        Self {
            unmetered,
            on_power,
            ..Self::default()
        }
    }

    /// The chosen start.
    pub fn when(&self) -> When {
        self.when
    }

    /// Choose the start.
    pub fn set_when(&mut self, w: When) {
        self.when = w;
    }

    /// The time field's text.
    pub fn at_text(&self) -> &str {
        &self.at_text
    }

    /// The time field changed.
    pub fn set_at_text(&mut self, t: impl Into<String>) {
        self.at_text = t.into();
    }

    /// "Only on unmetered network".
    pub fn unmetered(&self) -> bool {
        self.unmetered
    }

    /// Tick or untick it.
    pub fn set_unmetered(&mut self, on: bool) {
        self.unmetered = on;
    }

    /// "Only when plugged in".
    pub fn on_power(&self) -> bool {
        self.on_power
    }

    /// Tick or untick it.
    pub fn set_on_power(&mut self, on: bool) {
        self.on_power = on;
    }

    /// What to send; the error is in words.
    pub fn request(&self, s: &Strings) -> Result<ScheduleRequest, String> {
        let at_minutes = match self.when {
            When::At => Some(parse_clock(&self.at_text).ok_or_else(|| s.t("add-error-time"))?),
            _ => None,
        };
        Ok(ScheduleRequest {
            at_minutes,
            in_window: self.when == When::Window,
            unmetered: self.unmetered,
            on_power: self.on_power,
        })
    }
}

// ----------------------------------------------------------- the Automation page

/// Which days a new window covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DaysPreset {
    /// Every day.
    #[default]
    Daily,
    /// Monday to Friday.
    Weekdays,
    /// Saturday and Sunday.
    Weekends,
}

impl DaysPreset {
    /// All presets, in the order they are offered.
    pub const ALL: [DaysPreset; 3] = [
        DaysPreset::Daily,
        DaysPreset::Weekdays,
        DaysPreset::Weekends,
    ];

    /// The word the daemon's parser understands.
    pub fn word(self) -> &'static str {
        match self {
            DaysPreset::Daily => "daily",
            DaysPreset::Weekdays => "weekdays",
            DaysPreset::Weekends => "weekends",
        }
    }

    /// Message id of its label.
    pub fn label_id(self) -> &'static str {
        match self {
            DaysPreset::Daily => "automation-days-all",
            DaysPreset::Weekdays => "automation-days-weekdays",
            DaysPreset::Weekends => "automation-days-weekends",
        }
    }
}

/// A new window as the Automation page collects it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowForm {
    /// The days.
    pub days: DaysPreset,
    /// Start text (`01:00`).
    pub from: String,
    /// End text (`07:00`).
    pub to: String,
    /// Speed limit while open, in megabytes per second; empty = none.
    pub cap: String,
}

/// A checked new window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWindowRequest {
    /// `daily`, `weekdays` or `weekends`.
    pub days: &'static str,
    /// Start, minutes after midnight.
    pub start_min: u16,
    /// End, minutes after midnight.
    pub end_min: u16,
    /// Cap in bytes per second.
    pub cap_bps: Option<u64>,
}

impl WindowForm {
    /// Check the fields; the error is in words.
    pub fn request(&self, s: &Strings) -> Result<NewWindowRequest, String> {
        let start_min = parse_clock(&self.from).ok_or_else(|| s.t("automation-error-time"))?;
        let end_min = parse_clock(&self.to).ok_or_else(|| s.t("automation-error-time"))?;
        let cap_text = self.cap.trim().replace(',', ".");
        let cap_bps = if cap_text.is_empty() {
            None
        } else {
            match cap_text.parse::<f64>() {
                Ok(mb) if mb > 0.0 && mb < 100_000.0 => Some((mb * 1_000_000.0) as u64),
                _ => return Err(s.t("automation-error-cap")),
            }
        };
        Ok(NewWindowRequest {
            days: self.days.word(),
            start_min,
            end_min,
            cap_bps,
        })
    }
}

/// One download window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInput {
    /// Its number.
    pub id: i64,
    /// Day names, Monday first: `mon`, `tue`, ...
    pub days: Vec<String>,
    /// Start, minutes after midnight.
    pub start_min: u16,
    /// End, minutes after midnight.
    pub end_min: u16,
    /// Speed cap while open (bytes per second).
    pub cap_bps: Option<u64>,
}

/// One watched folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchInput {
    /// Its number.
    pub id: i64,
    /// The folder.
    pub path: String,
    /// Where its downloads go (`None`: the download folder).
    pub dest: Option<String>,
}

/// What the Automation page is fed with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutomationInput {
    /// The download windows.
    pub windows: Vec<WindowInput>,
    /// New downloads wait for an unmetered network.
    pub default_unmetered: bool,
    /// New downloads wait for mains power.
    pub default_on_power: bool,
    /// Watched folders.
    pub watch: Vec<WatchInput>,
    /// The window is open now (`None`: there is no window).
    pub window_open: Option<bool>,
    /// When the window next opens or closes (unix ms).
    pub window_changes_at_ms: Option<i64>,
    /// The speed cap an open window imposes.
    pub cap_bps: Option<u64>,
    /// The network is metered.
    pub metered: Option<bool>,
    /// The computer is on battery.
    pub on_battery: Option<bool>,
}

/// A line of the page with the number to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineVm {
    /// The row number in the daemon.
    pub id: i64,
    /// The words.
    pub text: String,
    /// A second, quieter line.
    pub detail: String,
}

/// The words of the Automation page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationVm {
    /// The download windows.
    pub windows: Vec<LineVm>,
    /// Whether the window is open and when that changes.
    pub window_status: Option<String>,
    /// The speed limit in force.
    pub cap_now: Option<String>,
    /// What the computer is like, when it matters.
    pub notes: Vec<String>,
    /// Watched folders.
    pub watch: Vec<LineVm>,
}

fn day_label(s: &Strings, name: &str) -> String {
    s.t(&format!("automation-day-{name}"))
}

fn days_text(s: &Strings, days: &[String]) -> String {
    const WEEK: [&str; 5] = ["mon", "tue", "wed", "thu", "fri"];
    let has = |d: &str| days.iter().any(|x| x == d);
    if days.len() == 7 {
        s.t("automation-days-all")
    } else if days.len() == 5 && WEEK.iter().all(|d| has(d)) {
        s.t("automation-days-weekdays")
    } else if days.len() == 2 && has("sat") && has("sun") {
        s.t("automation-days-weekends")
    } else {
        days.iter()
            .map(|d| day_label(s, d))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// "at 07:00", "tomorrow at 01:00" or "5 Mar at 01:00".
fn when_text(s: &Strings, ms: i64, ctx: &ViewCtx) -> String {
    let t = LocalTime::new(ms, ctx.utc_offset_min);
    let today = LocalTime::new(ctx.now_ms, ctx.utc_offset_min).day;
    if t.day <= today {
        s.f("automation-when-today", &[("time", t.clock().into())])
    } else if t.day == today + 1 {
        s.f("automation-when-tomorrow", &[("time", t.clock().into())])
    } else {
        s.f(
            "automation-when-date",
            &[("date", t.short_date().into()), ("time", t.clock().into())],
        )
    }
}

fn clock(minutes: u16) -> String {
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

impl AutomationInput {
    /// The page's words.
    pub fn view(&self, s: &Strings, ctx: &ViewCtx) -> AutomationVm {
        let windows = self
            .windows
            .iter()
            .map(|w| LineVm {
                id: w.id,
                text: if w.start_min == w.end_min {
                    s.f(
                        "automation-window-allday",
                        &[("days", days_text(s, &w.days).into())],
                    )
                } else {
                    s.f(
                        "automation-window-line",
                        &[
                            ("days", days_text(s, &w.days).into()),
                            ("from", clock(w.start_min).into()),
                            ("to", clock(w.end_min).into()),
                        ],
                    )
                },
                detail: w.cap_bps.map_or_else(String::new, |c| {
                    s.f(
                        "automation-window-cap",
                        &[("speed", format::speed(c).into())],
                    )
                }),
            })
            .collect();
        let window_status = match (self.window_open, self.window_changes_at_ms) {
            (Some(true), Some(ms)) => Some(s.f(
                "automation-window-open",
                &[("when", when_text(s, ms, ctx).into())],
            )),
            (Some(false), Some(ms)) => Some(s.f(
                "automation-window-closed",
                &[("when", when_text(s, ms, ctx).into())],
            )),
            (Some(true), None) => Some(s.t("automation-window-open-always")),
            (Some(false), None) => Some(s.t("automation-window-closed-always")),
            (None, _) => None,
        };
        let cap_now = self
            .cap_bps
            .map(|c| s.f("automation-cap-now", &[("speed", format::speed(c).into())]));
        let mut notes = Vec::new();
        if self.metered == Some(true) {
            notes.push(s.t("automation-note-metered"));
        }
        if self.on_battery == Some(true) {
            notes.push(s.t("automation-note-battery"));
        }
        let watch = self
            .watch
            .iter()
            .map(|w| LineVm {
                id: w.id,
                text: w.path.clone(),
                detail: match &w.dest {
                    Some(d) => s.f("automation-watch-dest", &[("folder", d.into())]),
                    None => s.t("automation-watch-dest-default"),
                },
            })
            .collect();
        AutomationVm {
            windows,
            window_status,
            cap_now,
            notes,
            watch,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_text() {
        assert_eq!(parse_clock("01:30"), Some(90));
        assert_eq!(parse_clock(" 7:05 "), Some(425));
        assert_eq!(parse_clock("23:59"), Some(1439));
        assert_eq!(parse_clock("24:00"), None);
        assert_eq!(parse_clock("1230"), None);
        assert_eq!(parse_clock("1:2:3"), None);
        assert_eq!(parse_clock(""), None);
    }

    #[test]
    fn schedule_request_follows_the_choice() {
        let s = Strings::en_us();
        let mut sch = Schedule::with_defaults(true, false);
        assert_eq!(
            sch.request(&s).unwrap(),
            ScheduleRequest {
                unmetered: true,
                ..ScheduleRequest::default()
            }
        );
        sch.set_when(When::At);
        assert_eq!(
            sch.request(&s).unwrap_err(),
            "Enter the time as hours and minutes, for example 01:30."
        );
        sch.set_at_text("01:30");
        assert_eq!(sch.request(&s).unwrap().at_minutes, Some(90));
        sch.set_when(When::Window);
        let r = sch.request(&s).unwrap();
        assert!(r.in_window && r.at_minutes.is_none());
    }

    #[test]
    fn window_form_checks_its_fields() {
        let s = Strings::en_us();
        let mut f = WindowForm {
            days: DaysPreset::Weekdays,
            from: "01:00".into(),
            to: "07:00".into(),
            cap: String::new(),
        };
        let r = f.request(&s).unwrap();
        assert_eq!(
            (r.days, r.start_min, r.end_min, r.cap_bps),
            ("weekdays", 60, 420, None)
        );
        f.cap = "2,5".into();
        assert_eq!(f.request(&s).unwrap().cap_bps, Some(2_500_000));
        f.cap = "fast".into();
        assert!(f.request(&s).is_err());
        f.cap = "0".into();
        assert!(f.request(&s).is_err());
        f.cap.clear();
        f.to = "later".into();
        assert!(f.request(&s).is_err());
    }
}
