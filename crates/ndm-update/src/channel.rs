//! Update channels and the person's update preferences.

use std::path::Path;

use semver::Version;
use serde::{Deserialize, Serialize};

/// Release channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    /// Releases that are ready for everyone.
    #[default]
    Stable,
    /// Earlier builds.
    Beta,
}

impl Channel {
    /// `stable` or `beta` (the feed's file name and `channel` field).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }

    /// Parse `stable` / `beta`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "stable" => Some(Self::Stable),
            "beta" => Some(Self::Beta),
            _ => None,
        }
    }
}

/// How long until the next automatic check: a day plus up to two hours of jitter.
pub const CHECK_INTERVAL_SECS: i64 = 86_400;
/// The jitter added to every wait.
pub const JITTER_SECS: i64 = 7_200;
/// After a failed check, try again in this long (plus jitter).
pub const RETRY_SECS: i64 = 6 * 3_600;

/// What the person chose, and what the updater remembers between runs. Stored as JSON
/// next to the other settings (`update.json`); nothing here leaves the machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// "Check for updates automatically".
    pub auto_check: bool,
    /// Which channel to follow.
    pub channel: Channel,
    /// Another feed location (an `https` URL of a folder holding `stable.json` and
    /// `beta.json`); `None` is the built-in one. The feed must still carry our signature.
    pub feed_base: Option<String>,
    /// When the last check ran (Unix seconds).
    pub last_check_at: Option<i64>,
    /// Do not check automatically before this (Unix seconds).
    pub next_check_at: Option<i64>,
    /// Highest feed version ever accepted (rollback guard).
    pub highest_seen: Option<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            auto_check: true,
            channel: Channel::Stable,
            feed_base: None,
            last_check_at: None,
            next_check_at: None,
            highest_seen: None,
        }
    }
}

impl Prefs {
    /// Read the file; a missing or unreadable file gives the defaults.
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Write the file (temp file, then rename).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)
    }

    /// Is an automatic check due? Never when switched off.
    pub fn due(&self, now: i64) -> bool {
        self.auto_check && self.next_check_at.is_none_or(|t| now >= t)
    }

    /// The highest version seen, parsed.
    pub fn highest(&self) -> Option<Version> {
        self.highest_seen
            .as_deref()
            .and_then(|v| Version::parse(v).ok())
    }

    /// Note a check that ran at `now`; `ok` picks the wait until the next one.
    pub fn record(&mut self, now: i64, ok: bool, seen: Option<&Version>) {
        self.last_check_at = Some(now);
        self.next_check_at =
            Some(now + if ok { CHECK_INTERVAL_SECS } else { RETRY_SECS } + jitter());
        if let Some(v) = seen
            && self.highest().is_none_or(|h| *v > h)
        {
            self.highest_seen = Some(v.to_string());
        }
    }
}

/// A random number of seconds in `0..JITTER_SECS`.
fn jitter() -> i64 {
    let mut b = [0u8; 4];
    if getrandom::fill(&mut b).is_err() {
        return JITTER_SECS / 2;
    }
    i64::from(u32::from_le_bytes(b)) % JITTER_SECS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_on_and_stable_and_survive_a_round_trip() {
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("sub").join("update.json");
        assert_eq!(Prefs::load(&p), Prefs::default());
        let mut prefs = Prefs {
            channel: Channel::Beta,
            ..Prefs::default()
        };
        assert!(prefs.auto_check);
        prefs.record(1_000, true, Some(&Version::new(0, 2, 0)));
        prefs.save(&p).expect("save");
        assert_eq!(Prefs::load(&p), prefs);
        // Unknown fields from a newer version and garbage do not break loading.
        std::fs::write(&p, br#"{"auto_check":false,"surprise":1}"#).expect("write");
        assert!(!Prefs::load(&p).auto_check);
        std::fs::write(&p, b"not json").expect("write");
        assert_eq!(Prefs::load(&p), Prefs::default());
    }

    #[test]
    fn checks_are_a_day_apart_with_jitter_and_the_switch_wins() {
        let mut p = Prefs::default();
        assert!(p.due(5), "never checked: due");
        p.record(1_000, true, None);
        let next = p.next_check_at.expect("next");
        assert!(
            (1_000 + CHECK_INTERVAL_SECS..1_000 + CHECK_INTERVAL_SECS + JITTER_SECS)
                .contains(&next)
        );
        assert!(!p.due(next - 1));
        assert!(p.due(next));
        p.auto_check = false;
        assert!(!p.due(next + 10_000_000), "switched off never fires");
        // A failed check retries sooner than a day.
        p.auto_check = true;
        p.record(2_000, false, None);
        assert!(p.next_check_at.expect("next") < 2_000 + CHECK_INTERVAL_SECS);
    }

    #[test]
    fn highest_seen_only_goes_up() {
        let mut p = Prefs::default();
        p.record(1, true, Some(&Version::new(0, 3, 0)));
        p.record(2, true, Some(&Version::new(0, 2, 0)));
        assert_eq!(p.highest(), Some(Version::new(0, 3, 0)));
    }
}
