//! When NDM may close itself once its downloads are done (the choice "Close NDM" of the
//! setting "When nothing is downloading"), and the two questions of running in the background that need no
//! Android: whether to ask about the battery limits, and whether the last process ended
//! because NDM closed itself.

use std::sync::atomic::Ordering;

use crate::app::{Core, lock};
use crate::records::Activity;

/// How long after closing itself the end of the process is still counted as NDM's own.
const OWN_END_MS: i64 = 60_000;

/// The setting "When nothing is downloading". The app stores it: it is read after a reboot
/// before the database is open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, uniffi::Enum)]
pub enum WhenIdle {
    /// NDM stays as it is, and Android may close it later.
    #[default]
    Decide,
    /// Close the app and its background service once everything is done.
    Close,
    /// Keep the phone available to the person's other devices: never close.
    Stay,
}

/// What only the app knows when it asks whether it may close.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, uniffi::Record)]
pub struct PhoneState {
    /// The app is on screen.
    pub visible: bool,
    /// A job, service or worker still runs.
    pub running: bool,
    /// Something is open on top of NDM that it opened itself: a picker, settings, a viewer.
    pub other_screen: bool,
    /// The person's choice.
    pub when_idle: WhenIdle,
}

/// Everything the decision is made of.
#[derive(Debug, Clone, Default)]
struct Facts {
    phone: PhoneState,
    /// A download or copy finished or failed during this run.
    something_ended: bool,
    /// `None`: nothing was looked at yet. Likewise while changes wait to be looked at.
    activity: Option<Activity>,
    /// A finished file is being copied out.
    publishing: bool,
    /// Another device fetches a file from this phone.
    serving: bool,
    /// This phone helps another device with its download.
    helping: bool,
    pairing: bool,
}

/// Paused downloads, and those waiting for Wi-Fi, the charger or a time, are no reason to
/// stay: WorkManager wakes the app for them.
fn may_close(f: &Facts) -> bool {
    let idle = f
        .activity
        .as_ref()
        .is_some_and(|a| a.active == 0 && !a.stopped_with_work);
    f.phone.when_idle == WhenIdle::Close
        && f.something_ended
        && idle
        && !f.phone.visible
        && !f.phone.running
        && !f.phone.other_screen
        && !f.publishing
        && !f.serving
        && !f.helping
        && !f.pairing
}

/// When the question about background limits comes up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, uniffi::Record)]
pub struct AskFacts {
    /// The app is battery-optimised or background-restricted.
    pub limited: bool,
    /// How often it has been answered so far.
    pub asked: u32,
    /// The person left the app while a transfer ran.
    pub left_running: bool,
    /// The system ended a transfer in the background with work left.
    pub interrupted: bool,
}

/// Asked once by itself, and once more only after a real interruption.
#[uniffi::export]
pub fn ask_about_background(f: AskFacts) -> bool {
    f.limited
        && match f.asked {
            0 => f.left_running || f.interrupted,
            1 => f.interrupted,
            _ => false,
        }
}

/// Whether the end of the last process (at `ended_ms`) came from NDM closing itself (at
/// `closed_ms`, 0: it never did). Android may record the removal of the app's own task like
/// an end asked for by the person, and that would pause downloads at the next start.
#[uniffi::export]
pub fn ended_by_closing(closed_ms: i64, ended_ms: i64) -> bool {
    // A second of slack: the two clocks are the same, their reading is not.
    closed_ms > 0 && (-1000..=OWN_END_MS).contains(&ended_ms.saturating_sub(closed_ms))
}

#[uniffi::export]
impl Core {
    /// Whether NDM may close itself now. Asked again after a short grace, never only once.
    pub fn may_close(&self, phone: PhoneState) -> bool {
        may_close(&self.facts(phone))
    }

    /// Stop for closing: checkpoints are written, transfers, torrents and the mesh end.
    /// The core stays usable: [`Core::reopen`], or the next start of a transfer.
    pub async fn close_down(&self) {
        let name = lock(&self.devices).name.clone();
        self.set_present(false, name).await;
        self.stop(crate::text("wait-stopped")).await;
        // What ended so far is no reason to close a second time.
        self.ended.store(0, Ordering::Relaxed);
    }

    /// The person came back while [`Core::close_down`] was at work.
    pub async fn reopen(&self) {
        self.resume().await;
        let name = lock(&self.devices).name.clone();
        self.set_present(true, name).await;
    }
}

impl Core {
    fn facts(&self, phone: PhoneState) -> Facts {
        let (activity, pairing) = {
            let ui = lock(&self.ui);
            (
                ui.activity.clone().filter(|_| !ui.co.has_pending()),
                self.mesh()
                    .and_then(|m| m.pairing())
                    .is_some_and(|p| !crate::devices::pairing_over(p)),
            )
        };
        Facts {
            phone,
            something_ended: self.ended.load(Ordering::Relaxed) > 0,
            activity,
            publishing: !lock(&self.publishing).is_empty(),
            serving: self.mesh().is_some_and(|m| m.serving() > 0),
            helping: lock(&self.together)
                .as_ref()
                .is_some_and(|t| t.helping() > 0),
            pairing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Facts {
        Facts {
            phone: PhoneState {
                when_idle: WhenIdle::Close,
                ..PhoneState::default()
            },
            something_ended: true,
            activity: Some(Activity::default()),
            ..Facts::default()
        }
    }

    fn with(change: impl FnOnce(&mut Facts)) -> bool {
        let mut f = ready();
        change(&mut f);
        may_close(&f)
    }

    #[test]
    fn everything_done_may_close() {
        assert!(may_close(&ready()));
    }

    #[test]
    fn each_reason_to_stay_is_enough() {
        assert!(!with(|f| f.phone.when_idle = WhenIdle::Decide));
        assert!(!with(|f| f.phone.when_idle = WhenIdle::Stay));
        assert!(!with(|f| f.something_ended = false));
        assert!(!with(|f| f.activity = None));
        assert!(!with(|f| f.activity.as_mut().unwrap().active = 1));
        assert!(!with(
            |f| f.activity.as_mut().unwrap().stopped_with_work = true
        ));
        assert!(!with(|f| f.phone.visible = true));
        assert!(!with(|f| f.phone.running = true));
        assert!(!with(|f| f.phone.other_screen = true));
        assert!(!with(|f| f.publishing = true));
        assert!(!with(|f| f.serving = true));
        assert!(!with(|f| f.helping = true));
        assert!(!with(|f| f.pairing = true));
    }

    #[test]
    fn waiting_for_wifi_the_charger_or_a_time_is_no_reason_to_stay() {
        assert!(with(|f| {
            let wake = &mut f.activity.as_mut().unwrap().wake;
            wake.unmetered = true;
            wake.charging = true;
            wake.at_ms = Some(1);
        }));
    }

    #[test]
    fn asked_once_and_once_more_after_an_interruption() {
        let ask = |limited, asked, left_running, interrupted| {
            ask_about_background(AskFacts {
                limited,
                asked,
                left_running,
                interrupted,
            })
        };
        assert!(!ask(true, 0, false, false));
        assert!(ask(true, 0, true, false));
        assert!(ask(true, 0, false, true));
        assert!(!ask(false, 0, true, true));
        assert!(!ask(true, 1, true, false));
        assert!(ask(true, 1, false, true));
        assert!(!ask(true, 2, true, true));
    }

    #[test]
    fn only_an_end_right_after_closing_is_ndms_own() {
        let at = 1_000_000;
        assert!(ended_by_closing(at, at));
        assert!(ended_by_closing(at, at - 500));
        assert!(ended_by_closing(at, at + OWN_END_MS));
        assert!(!ended_by_closing(at, at + OWN_END_MS + 1));
        assert!(!ended_by_closing(at, at - 5000));
        assert!(!ended_by_closing(0, 10));
    }
}
