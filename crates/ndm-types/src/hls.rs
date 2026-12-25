//! What a look at a video in pieces (HLS or DASH) tells, before anything is downloaded.

use serde::{Deserialize, Serialize};

/// Why NDM cannot take the video.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HlsProblem {
    /// The pieces are encrypted.
    Encrypted,
    /// A broadcast without an end.
    Live,
    /// The sound comes apart from the picture in a form that cannot be joined yet.
    SeparateSoundInTs,
}

/// One quality on offer.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HlsQuality {
    /// Picture height; give it to [`crate::Source::Hls`] to get this one.
    pub height: Option<u32>,
    /// Picture width.
    pub width: Option<u32>,
    /// Declared peak bits per second.
    pub bandwidth: Option<u64>,
    /// Size guessed from the bandwidth and the length: usually too large.
    pub estimated_bytes: Option<u64>,
}

/// A video in pieces, as far as its manifest (and HLS playlists) tell.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HlsInfo {
    /// A name for it, if the address gives one.
    pub title: Option<String>,
    /// Best first. One entry without numbers when the site offers no choice.
    pub qualities: Vec<HlsQuality>,
    /// Playing time (0 when the video cannot be taken and the time is not known).
    pub seconds: u64,
    /// Set when NDM cannot take it.
    pub problem: Option<HlsProblem>,
}
