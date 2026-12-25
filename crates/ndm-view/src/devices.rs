//! The Devices page: this person's other devices, letting one in, and what they download.

use ndm_proto::{
    DeviceJobs, DeviceList, DeviceSettings, LOW_BATTERY_PERCENT, PairingState, PairingView, Role,
    low_battery,
};

use crate::job::Job;
use crate::row::{row_vm, when};
use crate::{Arg, FileKind, Filter, JobInput, RowId, StateInput, Strings, ViewCtx, format};

/// One device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceVm {
    /// The daemon's id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// It is the one being used.
    pub this: bool,
    /// It answered just now (this one always).
    pub online: bool,
    /// "This computer", "Online · 120 GB free" or "Last seen yesterday 11:08".
    pub status: String,
    /// "Admin", ...
    pub role: String,
    /// The role itself.
    pub role_value: Role,
    /// Phone or computer, for the icon.
    pub phone: bool,
    /// Downloads can be started there now.
    pub takes_downloads: bool,
}

/// The page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicesVm {
    /// There is a group with someone else in it, or there was one until this device was removed.
    pub paired: bool,
    /// Another device took this one out: say so, and offer to leave.
    pub removed: bool,
    /// This device first.
    pub devices: Vec<DeviceVm>,
    /// This device may let others in, rename and remove them.
    pub can_manage: bool,
}

/// The page from the daemon's answer.
pub fn devices_vm(list: &DeviceList, s: &Strings, ctx: &ViewCtx) -> DevicesVm {
    let devices: Vec<_> = list
        .devices
        .iter()
        .map(|d| {
            let caps = d.capabilities.as_ref();
            let status = if d.this {
                s.t("devices-this")
            } else if d.online {
                match caps.and_then(|c| c.free_bytes) {
                    Some(b) => s.f("devices-online-free", &[("size", format::size(b).into())]),
                    None => s.t("devices-online"),
                }
            } else {
                match d.last_seen_ms {
                    Some(ms) => s.f("devices-last-seen", &[("when", when(s, ms, ctx).into())]),
                    None => s.t("devices-offline"),
                }
            };
            DeviceVm {
                id: d.id.clone(),
                name: d.name.clone(),
                this: d.this,
                online: d.this || d.online,
                status,
                role: s.t(role_label(d.role)),
                role_value: d.role,
                phone: caps.is_some_and(|c| c.os == "android"),
                takes_downloads: !d.this && d.online && caps.is_some_and(|c| c.accepts_jobs),
            }
        })
        .collect();
    let me = list.devices.iter().find(|d| d.this);
    DevicesVm {
        // While the first pairing goes on there is no group yet.
        paired: !devices.is_empty() || list.removed,
        removed: list.removed,
        can_manage: me.is_none_or(|d| d.role == Role::Admin) && !list.removed,
        devices,
    }
}

/// Whether there is another paired device that could help with a download.
pub fn has_other_devices(list: &DeviceList) -> bool {
    !list.removed && list.devices.iter().any(|d| !d.this)
}

/// The line under "Help my other devices with their downloads".
pub fn help_line(s: &Strings) -> String {
    s.f("devices-help-help", &[low_at()])
}

fn low_at() -> (&'static str, Arg) {
    ("low", u64::from(LOW_BATTERY_PERCENT).into())
}

/// This device's network and battery, for [`help_notes`].
#[derive(Debug, Clone, Copy, Default)]
pub struct HelpState {
    /// The connection is metered (`None`: cannot be told).
    pub metered: Option<bool>,
    /// Whether this device then treats it as metered: a phone does, a computer does not.
    pub unknown_is_metered: bool,
    /// Running on battery (`None`: unknown or no battery).
    pub on_battery: Option<bool>,
    /// Charge of the battery, 0 to 100.
    pub battery_percent: Option<u8>,
}

/// Why this device does not help right now although helping is on: what to warn of under
/// the switch, the connection first. Empty when it does help or helping is off. Decided by
/// [`DeviceSettings::held_back`], as the refusal itself is.
pub fn help_notes(own: &DeviceSettings, now: HelpState, s: &Strings) -> Vec<String> {
    if !own.help {
        return Vec::new();
    }
    let held = own.held_back(
        now.metered.unwrap_or(now.unknown_is_metered),
        low_battery(now.on_battery, now.battery_percent),
    );
    let mut notes = Vec::new();
    if held.metered {
        notes.push(s.t(match now.metered {
            Some(_) => "devices-help-metered",
            None => "devices-help-unknown",
        }));
    }
    if let (true, Some(percent)) = (held.low_battery, now.battery_percent) {
        let percent = ("percent", u64::from(percent).into());
        notes.push(s.f("devices-help-battery", &[percent, low_at()]));
    }
    notes
}

/// [`help_notes`] on a computer, from what the daemon says about itself in the list.
pub fn own_help_notes(list: &DeviceList, own: &DeviceSettings, s: &Strings) -> Vec<String> {
    let caps = list.devices.iter().find(|d| d.this);
    let Some(caps) = caps.and_then(|d| d.capabilities.as_ref()) else {
        return Vec::new();
    };
    let now = HelpState {
        metered: caps.metered,
        unknown_is_metered: false,
        on_battery: caps.on_battery,
        battery_percent: caps.battery_percent,
    };
    help_notes(own, now, s)
}

/// Message id of a role's name; with `-help` appended, of what it may do.
pub fn role_label(r: Role) -> &'static str {
    match r {
        Role::Admin => "devices-role-admin",
        Role::Member => "devices-role-member",
        Role::ReceiveOnly => "devices-role-receive",
    }
}

/// The dialog that pairs two devices, on either side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairVm {
    /// "Add a device", "Do both show the same digits?", ...
    pub title: String,
    /// What to do now.
    pub text: String,
    /// To copy or scan; only while it works.
    pub code: Option<String>,
    /// Whole seconds the code still works.
    pub seconds_left: Option<u64>,
    /// "506 576".
    pub digits: Option<String>,
    /// This side has to say yes or no.
    pub asks: bool,
    /// It is over, well or not.
    pub over: bool,
    /// It did not work.
    pub failed: bool,
}

/// The dialog from the daemon's answer.
pub fn pair_vm(p: &PairingView, s: &Strings, now_ms: i64) -> PairVm {
    let peer = p.peer.clone().unwrap_or_else(|| s.t("devices-other"));
    let named = |id| s.f(id, &[("name", peer.clone().into())]);
    let left = u64::try_from((p.expires_at_ms - now_ms).max(0) / 1000).unwrap_or(0);
    let (title, text) = match (p.state, p.offering) {
        (PairingState::Waiting, true) => (s.t("pair-offer-title"), s.t("pair-offer-text")),
        (PairingState::Waiting, false) => (s.t("pair-join-title"), s.t("pair-joining")),
        (PairingState::Confirm, true) => (s.t("pair-compare-title"), named("pair-compare-text")),
        (PairingState::Confirm, false) => (s.t("pair-compare-title"), named("pair-approve-there")),
        (PairingState::Done, _) => (s.t("pair-done-title"), named("pair-done-text")),
        (PairingState::Failed, _) => (
            s.t("pair-failed-title"),
            s.f(
                "pair-failed-text",
                &[(
                    "reason",
                    sentence(p.error.as_deref().unwrap_or_default()).into(),
                )],
            ),
        ),
    };
    let waits = p.state == PairingState::Waiting && p.offering;
    PairVm {
        title,
        text,
        code: p.code.clone().filter(|_| waits),
        seconds_left: waits.then_some(left),
        digits: p
            .confirmation
            .clone()
            .filter(|_| p.state == PairingState::Confirm),
        asks: p.state == PairingState::Confirm && p.offering,
        over: matches!(p.state, PairingState::Done | PairingState::Failed),
        failed: p.state == PairingState::Failed,
    }
}

/// The daemon's reasons begin in lower case and have no full stop.
fn sentence(reason: &str) -> String {
    let mut c = reason.trim_end_matches('.').chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// A download on another device.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRowVm {
    /// Device id.
    pub device: String,
    /// Device name.
    pub device_name: String,
    /// The job's key there.
    pub key: String,
    /// File name.
    pub name: String,
    /// Icon and colour of the tile.
    pub kind: FileKind,
    /// "server · example.org · 2 min left".
    pub detail: String,
    /// "43%", else empty.
    pub percent: String,
    /// Share that is there, 0 to 1; `None` for finished and failed ones.
    pub fill: Option<f32>,
    /// `Some(true)`: can be paused. `Some(false)`: can be resumed.
    pub pause: Option<bool>,
    /// Bytes are moving (not waiting or paused).
    pub moving: bool,
    /// Running, waiting or paused: not finished and not failed.
    pub unfinished: bool,
    /// Finished with one file: it can be copied here.
    pub can_copy: bool,
}

/// The downloads of the other devices, newest first per device.
pub fn remote_rows(all: &[DeviceJobs], s: &Strings, ctx: &ViewCtx) -> Vec<RemoteRowVm> {
    let mut out = Vec::new();
    for d in all.iter().filter(|d| !d.this) {
        for j in &d.jobs {
            let job = Job::new(RowId(0), JobInput::from(j));
            let vm = row_vm(&job, s, ctx);
            let i = &job.input;
            let one_file = i.torrent.as_ref().is_none_or(|t| t.files.len() == 1);
            out.push(RemoteRowVm {
                device: d.device.clone(),
                device_name: d.name.clone(),
                key: i.key.clone(),
                detail: format!("{} \u{b7} {}", d.name, vm.secondary_text()),
                name: vm.name,
                kind: vm.kind,
                percent: vm.percent,
                // By size, or for a video in pieces by its playing time: like the percentage.
                fill: vm.show_bar.then(|| {
                    i.share()
                        .map_or(0.0, |(there, all)| (there as f32 / all as f32).min(1.0))
                }),
                pause: vm.toggle.map(|a| a == crate::Action::Pause),
                moving: crate::row::is_moving(&i.state),
                unfinished: !matches!(Filter::of_state(&i.state), Filter::Done | Filter::Failed),
                can_copy: matches!(i.state, StateInput::Done) && one_file,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use ndm_proto::{Capabilities, DeviceView};

    use super::*;

    fn device(name: &str, this: bool, online: bool) -> DeviceView {
        DeviceView {
            id: format!("d1-{name}"),
            name: name.into(),
            role: Role::Member,
            this,
            online,
            last_seen_ms: None,
            capabilities: online.then(|| Capabilities {
                os: "android".into(),
                accepts_jobs: true,
                free_bytes: Some(120_000_000_000),
                ..Capabilities::default()
            }),
        }
    }

    #[test]
    fn only_another_paired_device_can_help() {
        let mut list = DeviceList::default();
        assert!(!has_other_devices(&list));
        list.devices.push(device("desk", true, false));
        assert!(!has_other_devices(&list), "alone in its group");
        // Also while it is not there: it is asked when the download goes on.
        list.devices.push(device("phone", false, false));
        assert!(has_other_devices(&list));
        list.removed = true;
        assert!(!has_other_devices(&list));
    }

    #[test]
    fn devices_say_how_they_are() {
        let s = Strings::en_us();
        let ctx = ViewCtx::default();
        let empty = devices_vm(&DeviceList::default(), &s, &ctx);
        assert!(!empty.paired && empty.can_manage);
        let mut me = device("desk", true, false);
        me.role = Role::Admin;
        let list = DeviceList {
            enabled: true,
            removed: false,
            devices: vec![
                me,
                device("phone", false, true),
                device("nas", false, false),
            ],
        };
        let vm = devices_vm(&list, &s, &ctx);
        assert!(vm.paired && vm.can_manage);
        let status: Vec<_> = vm.devices.iter().map(|d| d.status.as_str()).collect();
        assert_eq!(
            status,
            ["This device", "Online \u{b7} 120 GB free", "Offline"]
        );
        assert!(vm.devices[1].takes_downloads && vm.devices[1].phone);
        assert!(!vm.devices[0].takes_downloads && !vm.devices[2].takes_downloads);
    }

    #[test]
    fn the_switch_says_the_rule_with_the_threshold() {
        assert_eq!(
            help_line(&Strings::en_us()),
            "Fetches parts for them over this device's internet connection. Stops below 20% \
             battery unless charging, and on metered connections."
        );
    }

    #[test]
    fn a_device_that_does_not_help_says_why() {
        let s = Strings::en_us();
        let mut own = DeviceSettings::default();
        let notes = |own: &DeviceSettings, metered, on_battery, percent| {
            let now = HelpState {
                metered,
                unknown_is_metered: false,
                on_battery: Some(on_battery),
                battery_percent: percent,
            };
            help_notes(own, now, &s)
        };
        let metered = "Not helping now: this connection is metered, so it could cost you money.";
        let battery = "Not helping now: battery is at 19%. It helps again when charging or at 20%.";
        let no = Vec::<String>::new();
        assert_eq!(notes(&own, Some(false), true, Some(19)), [battery]);
        assert_eq!(notes(&own, Some(false), true, Some(20)), no);
        assert_eq!(notes(&own, Some(false), true, Some(21)), no);
        assert_eq!(notes(&own, Some(false), false, Some(5)), no);
        assert_eq!(notes(&own, Some(false), true, None), no);
        assert_eq!(notes(&own, None, false, None), no);
        assert_eq!(notes(&own, Some(true), false, None), [metered]);
        assert_eq!(notes(&own, Some(true), true, Some(19)), [metered, battery]);
        own.help_on_battery = true;
        assert_eq!(notes(&own, Some(true), true, Some(19)), [metered]);
        own.help_on_metered = true;
        assert_eq!(notes(&own, Some(true), true, Some(19)), no);
        own = DeviceSettings {
            help: false,
            ..DeviceSettings::default()
        };
        assert_eq!(notes(&own, Some(true), true, Some(19)), no);
    }

    #[test]
    fn a_computer_reads_its_own_entry() {
        let s = Strings::en_us();
        let mut me = device("desk", true, true);
        let caps = me.capabilities.as_mut().expect("caps");
        (caps.on_battery, caps.battery_percent) = (Some(true), Some(7));
        let list = DeviceList {
            devices: vec![me],
            ..DeviceList::default()
        };
        let notes = own_help_notes(&list, &DeviceSettings::default(), &s);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("at 7%"), "{}", notes[0]);
    }

    #[test]
    fn only_the_side_that_lets_in_is_asked() {
        let s = Strings::en_us();
        let mut p = PairingView {
            state: PairingState::Waiting,
            offering: true,
            code: Some("ndm-pair-1:abc".into()),
            expires_at_ms: 90_500,
            confirmation: None,
            peer: None,
            error: None,
        };
        let vm = pair_vm(&p, &s, 0);
        assert_eq!((vm.seconds_left, vm.asks), (Some(90), false));
        assert!(vm.code.is_some());
        p.state = PairingState::Confirm;
        p.confirmation = Some("506 576".into());
        p.peer = Some("phone".into());
        let vm = pair_vm(&p, &s, 0);
        assert!(vm.asks && vm.code.is_none() && vm.text.contains("phone"));
        p.offering = false;
        assert!(!pair_vm(&p, &s, 0).asks);
        p.state = PairingState::Failed;
        p.error = Some("the code has expired; nobody used it".into());
        let vm = pair_vm(&p, &s, 0);
        assert!(vm.failed && vm.digits.is_none());
        assert_eq!(
            vm.text,
            "The code has expired; nobody used it. Start again to get a new code."
        );
    }
}
