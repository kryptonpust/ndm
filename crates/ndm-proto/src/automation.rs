//! Wire types of the automation endpoints (`/automation/...`, `PUT /jobs/{id}/automation`).

use ndm_types::automation::{ConditionDefaults, WatchFolder, WindowDef};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// What the daemon sees right now, so a settings page can say why things wait.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct AutomationStatus {
    /// The time zone windows are read in (IANA name, or `UTC` if unknown).
    pub time_zone: String,
    /// Whether a download window is open now; unset when no window is defined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_open: Option<bool>,
    /// When the window next opens or closes (unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_changes_at_ms: Option<i64>,
    /// The speed cap in force because of an open window (bytes per second).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_bps: Option<u64>,
    /// The network is metered (unset: unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metered: Option<bool>,
    /// The computer runs on battery (unset: unknown or no battery).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_battery: Option<bool>,
    /// Charge of the battery, 0 to 100 (unset: unknown or no battery).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_percent: Option<u8>,
}

/// `GET /automation`: everything the Automation page shows.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct AutomationView {
    /// Download windows (the global "download window" is their union).
    pub windows: Vec<WindowDef>,
    /// Conditions new downloads get unless the request says otherwise.
    pub defaults: ConditionDefaults,
    /// Watched folders.
    pub watch: Vec<WatchFolder>,
    /// Live state.
    pub status: AutomationStatus,
}
