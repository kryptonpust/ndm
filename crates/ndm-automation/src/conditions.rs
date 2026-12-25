//! What the computer is like right now: is the network metered, is it on battery, and how
//! full that is.
//!
//! A [`Conditions`] source answers all in one sample. `None` means "cannot
//! tell" (a desktop without a battery, no NetworkManager, macOS for the
//! network); the gate treats that as satisfied, so a machine that cannot
//! report never stops a download for good.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

/// One reading of the computer's state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sample {
    /// The active network connection is metered (`None`: unknown).
    pub metered: Option<bool>,
    /// The computer runs on battery (`None`: unknown or no battery).
    pub on_battery: Option<bool>,
    /// Charge of the battery, 0 to 100 (`None`: unknown or no battery).
    pub battery_percent: Option<u8>,
}

/// Source of [`Sample`]s. Real on the desktop, [`FakeConditions`] in tests.
#[async_trait]
pub trait Conditions: Send + Sync {
    /// Read the current state. Must not block the runtime for long.
    async fn sample(&self) -> Sample;
}

/// A scripted source for tests: change the values, and the next sample follows.
#[derive(Debug, Clone, Default)]
pub struct FakeConditions {
    state: Arc<Mutex<Sample>>,
}

impl FakeConditions {
    /// Unknown everything.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set whether the network is metered.
    pub fn set_metered(&self, metered: Option<bool>) {
        self.lock().metered = metered;
    }

    /// Set whether the computer is on battery.
    pub fn set_on_battery(&self, on_battery: Option<bool>) {
        self.lock().on_battery = on_battery;
    }

    /// Set the charge of the battery.
    pub fn set_battery_percent(&self, percent: Option<u8>) {
        self.lock().battery_percent = percent;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Sample> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl Conditions for FakeConditions {
    async fn sample(&self) -> Sample {
        *self.lock()
    }
}

/// Conditions read from a small text file on every sample, so a test (or a
/// script) can flip them while a real daemon runs: lines `metered=true|false|unknown`,
/// `on_battery=true|false|unknown` and `battery_percent=0..100`. A missing file, and any
/// other value, means "unknown".
#[derive(Debug, Clone)]
pub struct FileConditions {
    path: std::path::PathBuf,
}

impl FileConditions {
    /// Read `path` on every sample.
    pub fn new(path: impl Into<std::path::PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

#[async_trait]
impl Conditions for FileConditions {
    async fn sample(&self) -> Sample {
        let text = tokio::fs::read_to_string(&self.path)
            .await
            .unwrap_or_default();
        let mut s = Sample::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            let flag = v.parse::<bool>().ok();
            match k.trim() {
                "metered" => s.metered = flag,
                "on_battery" => s.on_battery = flag,
                "battery_percent" => s.battery_percent = v.parse().ok().filter(|p| *p <= 100),
                _ => {}
            }
        }
        s
    }
}

/// The real thing: the operating system's answers.
///
/// | | metered network | on battery, and its charge |
/// |---|---|---|
/// | Linux | NetworkManager `Metered` over D-Bus | `starship-battery` (sysfs) |
/// | Windows | Network List Manager cost | `starship-battery` |
/// | macOS | not available (unknown) | `starship-battery` (IOKit) |
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemConditions;

#[async_trait]
impl Conditions for SystemConditions {
    async fn sample(&self) -> Sample {
        // Both probes do blocking I/O (D-Bus, sysfs, COM).
        match tokio::task::spawn_blocking(|| {
            let (on_battery, battery_percent) = system::battery();
            Sample {
                metered: system::metered(),
                on_battery,
                battery_percent,
            }
        })
        .await
        {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(error = %e, "reading the computer's state failed; treating it as unknown");
                Sample::default()
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod system {
    use zbus::{Connection, Proxy};

    // NetworkManager's NMMetered values.
    const YES: u32 = 1;
    const NO: u32 = 2;
    const GUESS_YES: u32 = 3;
    const GUESS_NO: u32 = 4;

    async fn read() -> zbus::Result<u32> {
        let conn = Connection::system().await?;
        let proxy = Proxy::new(
            &conn,
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
        )
        .await?;
        proxy.get_property("Metered").await
    }

    /// NetworkManager's view of the primary connection. No NetworkManager
    /// (or no system bus) reads as unknown. Blocking: called from `spawn_blocking`.
    pub(super) fn metered() -> Option<bool> {
        match zbus::block_on(read()) {
            Ok(YES | GUESS_YES) => Some(true),
            Ok(NO | GUESS_NO) => Some(false),
            Ok(_) => None,
            Err(e) => {
                tracing::debug!(error = %e, "cannot read NetworkManager's metered state");
                None
            }
        }
    }

    pub(super) use super::battery::read as battery;
}

#[cfg(windows)]
mod system {
    use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};

    /// The Internet connection profile's cost: fixed or variable plans, roaming and
    /// being over or near the data limit count as metered.
    pub(super) fn metered() -> Option<bool> {
        let read = || -> windows::core::Result<Option<bool>> {
            let cost = NetworkInformation::GetInternetConnectionProfile()?.GetConnectionCost()?;
            if cost.Roaming()? || cost.OverDataLimit()? || cost.ApproachingDataLimit()? {
                return Ok(Some(true));
            }
            let t = cost.NetworkCostType()?;
            Ok(if t == NetworkCostType::Unrestricted {
                Some(false)
            } else if t == NetworkCostType::Fixed || t == NetworkCostType::Variable {
                Some(true)
            } else {
                None
            })
        };
        read().unwrap_or_else(|e| {
            tracing::debug!(error = %e, "cannot read the network cost");
            None
        })
    }

    pub(super) use super::battery::read as battery;
}

#[cfg(target_os = "macos")]
mod system {
    pub(super) fn metered() -> Option<bool> {
        // No safe binding to NWPathMonitor (isExpensive) is available; unknown.
        None
    }

    pub(super) use super::battery::read as battery;
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod system {
    pub(super) fn metered() -> Option<bool> {
        None
    }

    pub(super) fn battery() -> (Option<bool>, Option<u8>) {
        (None, None)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod battery {
    use starship_battery::units::energy::watt_hour;
    use starship_battery::units::ratio::percent;
    use starship_battery::{Manager, State};

    /// Whether the computer runs on battery, and how full the batteries are together.
    ///
    /// On battery: at least one battery is discharging and none is charging or full (a
    /// laptop on AC reports charging, full or not-charging).
    pub(super) fn read() -> (Option<bool>, Option<u8>) {
        let Some(all) = Manager::new().ok().and_then(|m| m.batteries().ok()) else {
            return (None, None);
        };
        let mut charges = Vec::new();
        let mut discharging = false;
        let mut plugged = false;
        for b in all {
            let Ok(b) = b else { continue };
            match b.state() {
                State::Discharging => discharging = true,
                State::Charging | State::Full => plugged = true,
                _ => {}
            }
            charges.push(super::Charge {
                now: b.energy().get::<watt_hour>(),
                full: b.energy_full().get::<watt_hour>(),
                percent: b.state_of_charge().get::<percent>(),
            });
        }
        let on_battery = (!charges.is_empty()).then_some(discharging && !plugged);
        (on_battery, super::together(&charges))
    }
}

/// What one battery holds.
#[cfg(any(test, target_os = "linux", target_os = "macos", windows))]
struct Charge {
    /// Energy in it.
    now: f32,
    /// Energy it holds when full.
    full: f32,
    /// Its own state of charge, 0 to 100.
    percent: f32,
}

/// The charge of all batteries together, weighted by what each holds: a small full one does
/// not make up for a large empty one. Where the energy is not known, the mean of their own
/// figures. Rounded to the nearest whole percent, as systems show it.
#[cfg(any(test, target_os = "linux", target_os = "macos", windows))]
fn together(batteries: &[Charge]) -> Option<u8> {
    if batteries.is_empty() {
        return None;
    }
    let known = batteries.iter().all(|b| b.full > 0.0 && b.now.is_finite());
    let share = if known {
        let now: f32 = batteries.iter().map(|b| b.now).sum();
        let full: f32 = batteries.iter().map(|b| b.full).sum();
        now / full * 100.0
    } else {
        batteries.iter().map(|b| b.percent).sum::<f32>() / batteries.len() as f32
    };
    // Within 0 to 100, so the cast is exact.
    share
        .is_finite()
        .then(|| share.clamp(0.0, 100.0).round() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_batteries_count_by_what_they_hold() {
        let b = |now, full, percent| Charge { now, full, percent };
        assert_eq!(together(&[]), None);
        assert_eq!(together(&[b(19.0, 100.0, 19.0)]), Some(19));
        assert_eq!(
            together(&[b(10.0, 10.0, 100.0), b(0.0, 90.0, 0.0)]),
            Some(10)
        );
        // Energy not reported: their own figures.
        assert_eq!(together(&[b(0.0, 0.0, 30.0), b(0.0, 0.0, 50.0)]), Some(40));
        assert_eq!(together(&[b(0.0, 0.0, f32::NAN)]), None);
    }

    #[tokio::test]
    async fn a_file_says_how_the_computer_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conditions");
        let file = FileConditions::new(&path);
        assert_eq!(file.sample().await, Sample::default());
        std::fs::write(
            &path,
            "metered=false\non_battery=true\nbattery_percent=19\n",
        )
        .unwrap();
        assert_eq!(
            file.sample().await,
            Sample {
                metered: Some(false),
                on_battery: Some(true),
                battery_percent: Some(19),
            }
        );
        for bad in ["101", "-1", "unknown", "19.5", ""] {
            std::fs::write(&path, format!("battery_percent={bad}\n")).unwrap();
            assert_eq!(file.sample().await.battery_percent, None, "{bad}");
        }
    }
}
