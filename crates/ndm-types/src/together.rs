//! Downloading with several of the person's devices (`docs/cooperative-download.md`).

use serde::{Deserialize, Serialize};

/// Wish for help from other devices ([`crate::Policy::together`]).
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Together {
    /// Which devices may help, by name or id; the daemon keeps the ids. Unset: all that
    /// are willing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub devices: Option<Vec<String>>,
}

/// How the devices worked together ([`crate::Resolved::together`]). It stays with the
/// finished job, as the part of its receipt that says who fetched what.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TogetherInfo {
    /// Why no other device helps (any more), for the person to read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The devices that fetched something, or are about to; this one first. Empty when
    /// this device did it alone.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<DeviceShare>,
    /// Which parts of the file other devices fetched from the source, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<DevicePart>,
}

/// What one device did.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceShare {
    /// Device id.
    pub id: String,
    /// Its name then.
    pub name: String,
    /// It is the device the file is for.
    #[serde(default)]
    pub this: bool,
    /// Bytes of the file it fetched from the source.
    pub bytes: u64,
    /// Bytes per second it adds now (0 when it is done or gone).
    #[serde(default)]
    pub speed_bps: u64,
}

/// A range that another device fetched.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevicePart {
    /// First byte.
    pub start: u64,
    /// One past the last byte.
    pub end: u64,
    /// Which device: its place in [`TogetherInfo::devices`].
    pub device: usize,
}
