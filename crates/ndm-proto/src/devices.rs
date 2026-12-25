//! Wire types of NDM Mesh (`docs/mesh.md`): the `/devices/...` endpoints, and what two
//! devices tell each other about themselves.

use std::fmt;
use std::str::FromStr;

use ndm_types::{JobId, TypesError};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::wire::JobView;

/// What a device may do in the group. Ordered: each role includes the ones before it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// Other devices may start downloads on it; it may not ask anything of them.
    ReceiveOnly,
    /// May also start, see and control downloads on the other devices and get their files.
    Member,
    /// May also add, rename and remove devices and change roles.
    Admin,
}

impl Role {
    /// The wire and command-line spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::ReceiveOnly => "receive-only",
            Role::Member => "member",
            Role::Admin => "admin",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

impl FromStr for Role {
    type Err = TypesError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        [Role::ReceiveOnly, Role::Member, Role::Admin]
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| {
                TypesError::InvalidValue(format!(
                    "role {s:?} (expected admin, member or receive-only)"
                ))
            })
    }
}

/// What a device says about itself when asked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Capabilities {
    /// NDM version.
    pub version: String,
    /// `linux`, `windows`, `macos`, `android`.
    pub os: String,
    /// It takes downloads from other devices.
    pub accepts_jobs: bool,
    /// Largest download it takes, if limited.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_file_bytes: Option<u64>,
    /// Free space where such downloads go.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    /// Downloads not finished yet.
    pub unfinished_jobs: u32,
    /// On a metered network (unset: unknown).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metered: Option<bool>,
    /// On battery (unset: unknown or no battery).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_battery: Option<bool>,
    /// Charge of the battery, 0 to 100 (unset: unknown or no battery).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_percent: Option<u8>,
}

/// Below this charge, and not charging, a device is low on battery and by default does not
/// help others.
pub const LOW_BATTERY_PERCENT: u8 = 20;

/// Whether the battery is low: running on it, with less than [`LOW_BATTERY_PERCENT`] left.
/// A charge that is not known does not count as low.
pub fn low_battery(on_battery: Option<bool>, percent: Option<u8>) -> bool {
    on_battery == Some(true) && percent.is_some_and(|p| p < LOW_BATTERY_PERCENT)
}

/// What keeps a device from helping although helping is on. Both can apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeldBack {
    /// The connection is metered, and the settings do not allow that.
    pub metered: bool,
    /// The battery is low, and the settings do not allow that.
    pub low_battery: bool,
}

/// One device of the group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeviceView {
    /// Its id, `d1-` and 32 hex digits: a fingerprint of its two public keys.
    pub id: String,
    /// The name people gave it.
    pub name: String,
    /// What it may do.
    pub role: Role,
    /// It is the device you are asking.
    pub this: bool,
    /// It answered just now.
    pub online: bool,
    /// When it was last connected (unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_ms: Option<i64>,
    /// What it said about itself, if online.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Capabilities>,
}

/// `GET /devices`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeviceList {
    /// False until a device is paired: nothing listens and nothing is announced.
    pub enabled: bool,
    /// Set when another device took this one out of the group.
    #[serde(default)]
    pub removed: bool,
    /// The devices, this one first.
    pub devices: Vec<DeviceView>,
}

/// `GET`/`PUT /devices/settings`: this device's side of the mesh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct DeviceSettings {
    /// Let other devices start downloads here.
    pub accept_jobs: bool,
    /// Where they are saved: other devices can name a subfolder of it, nothing else. Unset:
    /// the default download folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Largest download another device may start here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_file_bytes: Option<u64>,
    /// An iroh relay (`https://...`) for devices that cannot reach each other directly. The
    /// same on all of them. Unset: no relay is ever contacted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    /// Help other devices with their downloads: fetch parts of a file over this device's
    /// internet connection and pass them on.
    pub help: bool,
    /// Also when the battery is low. Without it a device helps on battery until less than
    /// [`LOW_BATTERY_PERCENT`] percent are left.
    pub help_on_battery: bool,
    /// Also on a metered connection, which may cost money.
    pub help_on_metered: bool,
    /// Name of this device's internet connection. Devices with the same name share one
    /// line, so helping would gain nothing. Unset: NDM finds out by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

impl DeviceSettings {
    /// What keeps this device from helping now, apart from helping being switched off.
    pub fn held_back(&self, metered: bool, low_battery: bool) -> HeldBack {
        HeldBack {
            metered: metered && !self.help_on_metered,
            low_battery: low_battery && !self.help_on_battery,
        }
    }
}

impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            accept_jobs: true,
            folder: None,
            max_file_bytes: None,
            relay_url: None,
            help: true,
            help_on_battery: false,
            help_on_metered: false,
            line: None,
        }
    }
}

/// `POST /devices/pair`: let one new device join.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct StartPairing {
    /// Role of the new device (default `member`).
    pub role: Option<Role>,
    /// Name of *this* device, used when it has none yet.
    pub name: Option<String>,
}

/// `POST /devices/join`: join the group of the device that shows `code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct JoinDevices {
    /// The code (`ndm-pair-1:...`).
    pub code: String,
    /// Name of this device in the group.
    #[serde(default)]
    pub name: Option<String>,
}

/// `POST /devices/pair/answer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AnswerPairing {
    /// The two confirmation codes are the same: let the device in.
    pub approve: bool,
}

/// How far a pairing is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PairingState {
    /// Waiting for the other device (or connecting to it).
    Waiting,
    /// Both devices show `confirmation`; the existing one must approve.
    Confirm,
    /// Done: both devices are in the group.
    Done,
    /// It did not work; `error` says why. The code cannot be used again.
    Failed,
}

/// `GET /devices/pair`: the pairing going on, on either side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PairingView {
    /// How far it is.
    pub state: PairingState,
    /// This device lets the other in (false: it is the one joining).
    pub offering: bool,
    /// What the new device needs, as text or QR code. A secret: it lets one device ask to join.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// When the code stops working (unix ms).
    pub expires_at_ms: i64,
    /// Six digits, the same on both devices if nobody is in between.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<String>,
    /// The other device's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `PUT /devices/{id}`: what to change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct UpdateDevice {
    /// New name.
    pub name: Option<String>,
    /// New role.
    pub role: Option<Role>,
}

/// The downloads of one device, or why they are not known.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DeviceJobs {
    /// Device id.
    pub device: String,
    /// Device name.
    pub name: String,
    /// It is the device you are asking.
    pub this: bool,
    /// Why there are none to show (offline, not allowed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Newest first.
    pub jobs: Vec<JobView>,
}

/// What to do with a download on another device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobAction {
    /// Pause it.
    Pause,
    /// Continue it.
    Resume,
    /// Cancel it.
    Cancel,
}

impl JobAction {
    /// The wire spelling (also the last part of the URL).
    pub fn as_str(self) -> &'static str {
        match self {
            JobAction::Pause => "pause",
            JobAction::Resume => "resume",
            JobAction::Cancel => "cancel",
        }
    }
}

/// `POST /devices/{id}/jobs/{job}/fetch`: copy a finished file from there to here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FetchFile {
    /// Absolute path of the folder on this device.
    pub directory: String,
}

/// How far a copy is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FetchState {
    /// Waiting for the other device, which may be reading the file to compute its checksum.
    Connecting,
    /// Bytes are moving.
    Transferring,
    /// The file is there, and has the BLAKE3 the other device gave.
    Done,
    /// It stopped; asking again continues where it was.
    Failed,
    /// Stopped by the person; asking again continues where it was.
    Stopped,
}

/// A copy of a finished file from another device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FetchView {
    /// Id of this copy (forgotten when the daemon stops).
    pub id: String,
    /// Device id.
    pub device: String,
    /// The download on that device.
    #[schema(value_type = String)]
    pub job_id: JobId,
    /// How far it is.
    pub state: FetchState,
    /// File name.
    pub name: String,
    /// Size, once known.
    pub size: Option<u64>,
    /// Bytes here.
    pub bytes_done: u64,
    /// Bytes that were already here from an earlier try.
    pub resumed_from: u64,
    /// BLAKE3 of the file, once known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blake3: Option<String>,
    /// Where the finished file is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One line of `GET /devices/log`: what another device did, or tried to do, here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeviceLogEntry {
    /// When (unix ms).
    pub at_ms: i64,
    /// Who: its name then.
    pub device: String,
    /// What: `submit`, `pause`, `fetch`, `list`, ...
    pub action: String,
    /// It was allowed.
    pub allowed: bool,
    /// The download concerned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// More about it, or why it was refused.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_battery_is_low_below_the_threshold_and_not_while_charging() {
        assert!(low_battery(Some(true), Some(LOW_BATTERY_PERCENT - 1)));
        assert!(!low_battery(Some(true), Some(LOW_BATTERY_PERCENT)));
        assert!(!low_battery(Some(true), Some(LOW_BATTERY_PERCENT + 1)));
        assert!(!low_battery(Some(false), Some(5)));
        assert!(!low_battery(None, Some(5)));
        assert!(!low_battery(Some(true), None));
    }

    /// Older versions do not send the charge, and get nothing new when it is not known.
    #[test]
    fn the_charge_is_optional_on_the_wire() {
        let old: Capabilities =
            serde_json::from_str(r#"{"version":"0","on_battery":true}"#).expect("parses");
        assert_eq!(old.battery_percent, None);
        let out = serde_json::to_string(&old).expect("json");
        assert!(!out.contains("battery_percent"), "{out}");
    }

    #[test]
    fn the_settings_can_allow_what_holds_back() {
        let mut s = DeviceSettings::default();
        let both = s.held_back(true, true);
        assert!(both.metered && both.low_battery);
        assert_eq!(s.held_back(false, false), HeldBack::default());
        (s.help_on_metered, s.help_on_battery) = (true, true);
        assert_eq!(s.held_back(true, true), HeldBack::default());
    }
}
