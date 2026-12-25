//! Numbers and times as words. Pure functions; "now" and the time zone come in as arguments.
//!
//! Sizes are decimal (kB, MB, GB) like the mockups ("18.4 of 42.5 GB").

/// Scale a byte count to a unit: `(value, unit)`.
fn scale(bytes: u64) -> (f64, &'static str) {
    const UNITS: [(&str, f64); 4] = [("TB", 1e12), ("GB", 1e9), ("MB", 1e6), ("kB", 1e3)];
    for (unit, size) in UNITS {
        if bytes as f64 >= size {
            return (bytes as f64 / size, unit);
        }
    }
    (bytes as f64, "B")
}

/// One decimal below 100, none above ("6.1 GB", "42.5 GB", "754 MB").
fn number(v: f64, unit: &str) -> String {
    if unit == "B" || v >= 100.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

/// "754 MB".
pub fn size(bytes: u64) -> String {
    let (v, unit) = scale(bytes);
    format!("{} {unit}", number(v, unit))
}

/// "18.4 of 42.5 GB": both numbers in the unit of the total.
pub fn progress(done: u64, total: u64) -> String {
    let (t, unit) = scale(total);
    let factor = if t > 0.0 { total as f64 / t } else { 1.0 };
    let d = (done.min(total)) as f64 / factor;
    format!("{} of {} {unit}", number(d, unit), number(t, unit))
}

/// "61 MB/s"; one decimal below 10.
pub fn speed(bytes_per_sec: u64) -> String {
    let (v, unit) = scale(bytes_per_sec);
    let n = if unit == "B" || v >= 10.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    };
    format!("{n} {unit}/s")
}

/// "43%" (whole percent, never 100 before the job is done).
pub fn percent(done: u64, total: u64) -> String {
    format!("{}%", percent_value(done, total))
}

/// Whole percent 0..=100; 100 only when `done >= total`.
pub fn percent_value(done: u64, total: u64) -> u32 {
    if total == 0 {
        return 0;
    }
    if done >= total {
        return 100;
    }
    ((u128::from(done) * 100) / u128::from(total)).min(99) as u32
}

/// Thousands separators: 10000 -> "10,000".
pub fn count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Shorten the middle: `sha256:9f2c41…7be41a` style (`head` and `tail` characters kept).
pub fn middle(s: &str, head: usize, tail: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= head + tail + 1 {
        return s.to_owned();
    }
    let h: String = chars[..head].iter().collect();
    let t: String = chars[chars.len() - tail..].iter().collect();
    format!("{h}\u{2026}{t}")
}

/// A point in time seen from the person's time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    /// Days since 1970-01-01 in local time.
    pub day: i64,
    /// Minutes since local midnight.
    pub minute: u32,
}

impl LocalTime {
    /// Local time of a unix-millisecond timestamp at `utc_offset_min` minutes east of UTC.
    pub fn new(unix_ms: i64, utc_offset_min: i32) -> Self {
        let local_secs = unix_ms.div_euclid(1000) + i64::from(utc_offset_min) * 60;
        Self {
            day: local_secs.div_euclid(86_400),
            minute: (local_secs.rem_euclid(86_400) / 60) as u32,
        }
    }

    /// "11:08".
    pub fn clock(self) -> String {
        format!("{:02}:{:02}", self.minute / 60, self.minute % 60)
    }

    /// "12 Dec".
    pub fn short_date(self) -> String {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let (_, m, d) = civil_from_days(self.day);
        format!("{d} {}", MONTHS[(m - 1) as usize])
    }
}

/// Days since the epoch to (year, month 1-12, day 1-31) (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// How long is left, as parts for the strings: (unit, a, b).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eta {
    /// Seconds.
    Seconds(u64),
    /// Minutes.
    Minutes(u64),
    /// Hours and minutes.
    Hours(u64, u64),
    /// Days and hours.
    Days(u64, u64),
}

/// Time left at the current speed; `None` when it cannot be told.
pub fn eta(done: u64, total: Option<u64>, speed_bps: u64) -> Option<Eta> {
    let total = total?;
    if speed_bps == 0 || done >= total {
        return None;
    }
    let left = (total - done).div_ceil(speed_bps);
    Some(if left < 90 {
        Eta::Seconds(left.max(1))
    } else if left < 3600 {
        Eta::Minutes((left + 30) / 60)
    } else if left < 86_400 {
        let mins = (left + 30) / 60;
        Eta::Hours(mins / 60, mins % 60)
    } else {
        let hours = (left + 1800) / 3600;
        Eta::Days(hours / 24, hours % 24)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_the_mockups() {
        assert_eq!(size(754_000_000), "754 MB");
        assert_eq!(size(42_500_000_000), "42.5 GB");
        assert_eq!(size(6_100_000_000), "6.1 GB");
        assert_eq!(size(0), "0 B");
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_000), "1.0 kB");
        assert_eq!(progress(18_400_000_000, 42_500_000_000), "18.4 of 42.5 GB");
        assert_eq!(progress(700_000_000, 6_100_000_000), "0.7 of 6.1 GB");
        assert_eq!(progress(10, 5_000_000), "0.0 of 5.0 MB");
        assert_eq!(
            progress(9_000_000_000, 900),
            "900 of 900 B",
            "done is capped at the total"
        );
    }

    #[test]
    fn speeds() {
        assert_eq!(speed(61_000_000), "61 MB/s");
        assert_eq!(speed(8_200_000), "8.2 MB/s");
        assert_eq!(speed(0), "0 B/s");
        assert_eq!(speed(340_000), "340 kB/s");
    }

    #[test]
    fn percent_never_shows_100_early() {
        assert_eq!(percent(430, 1000), "43%");
        assert_eq!(percent(999, 1000), "99%");
        assert_eq!(percent(1000, 1000), "100%");
        assert_eq!(percent(5, 0), "0%");
    }

    #[test]
    fn counts_and_middle() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(10_000), "10,000");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(middle("9f2c41aaaaaaaa7be41a", 6, 6), "9f2c41\u{2026}7be41a");
        assert_eq!(middle("short", 6, 6), "short");
    }

    #[test]
    fn local_time() {
        // 2026-12-18 11:08:00 UTC
        let ms = 1_797_592_080_000;
        let t = LocalTime::new(ms, 0);
        assert_eq!(t.clock(), "11:08");
        assert_eq!(t.short_date(), "18 Dec");
        let t = LocalTime::new(ms, 330);
        assert_eq!(t.clock(), "16:38");
        let t = LocalTime::new(ms, -12 * 60);
        assert_eq!(t.clock(), "23:08");
        assert_eq!(t.short_date(), "17 Dec");
        assert_eq!(LocalTime::new(0, 0).short_date(), "1 Jan");
        assert_eq!(LocalTime::new(951_782_400_000, 0).short_date(), "29 Feb");
    }

    #[test]
    fn eta_steps() {
        assert_eq!(eta(0, Some(100), 0), None);
        assert_eq!(eta(100, Some(100), 5), None);
        assert_eq!(eta(0, None, 5), None);
        assert_eq!(eta(0, Some(10), 100), Some(Eta::Seconds(1)));
        assert_eq!(eta(0, Some(60 * 100), 100), Some(Eta::Seconds(60)));
        assert_eq!(eta(0, Some(360 * 100), 100), Some(Eta::Minutes(6)));
        assert_eq!(eta(0, Some(4800 * 100), 100), Some(Eta::Hours(1, 20)));
        assert_eq!(eta(0, Some(100_000 * 100), 100), Some(Eta::Days(1, 4)));
    }
}
