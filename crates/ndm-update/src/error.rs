//! Update errors. The text is plain words; [`ErrorKind`] is what the UI keys its own
//! sentences on.

/// What kind of thing went wrong (stable keys for the UI strings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// No update key is built into this copy: updates are off.
    NotConfigured,
    /// The feed or the file could not be fetched.
    Network,
    /// The feed's signatures did not verify (or it is signed by an unknown key).
    Signature,
    /// The feed is too old (expired) or its dates are wrong.
    Expired,
    /// The feed is older than one already seen.
    Downgrade,
    /// The feed is not in the expected shape or is for another channel.
    Malformed,
    /// The downloaded file does not match its size or hashes.
    Hash,
    /// The file could not be put in place.
    Install,
}

impl ErrorKind {
    /// Short key used in string ids: `update-failed-<key>`.
    pub fn key(self) -> &'static str {
        match self {
            Self::NotConfigured => "not-configured",
            Self::Network => "network",
            Self::Signature => "signature",
            Self::Expired => "expired",
            Self::Downgrade => "downgrade",
            Self::Malformed => "malformed",
            Self::Hash => "hash",
            Self::Install => "install",
        }
    }
}

/// Everything that can stop an update.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    /// No update key is built in (the key constant is empty): nothing is ever fetched.
    #[error("updates are not set up in this build (no update key)")]
    NotConfigured,
    /// Connection, TLS, HTTP status or timeout.
    #[error("couldn't reach the update server: {0}")]
    Network(String),
    /// The feed did not pass its signature check.
    #[error("the update feed failed its signature check: {0}")]
    Signature(String),
    /// The feed's validity window has passed (or its dates are not sensible).
    #[error("the update feed is out of date: {0}")]
    Expired(String),
    /// The feed's version is lower than one seen before.
    #[error("the update feed is older ({got}) than one already seen ({seen})")]
    Downgrade {
        /// Version in the feed.
        got: String,
        /// Highest version seen before.
        seen: String,
    },
    /// Wrong shape, wrong channel, bad URLs or sizes.
    #[error("the update feed is not valid: {0}")]
    Malformed(String),
    /// A downloaded file's size or hash differs from the signed feed.
    #[error("the downloaded file does not match the signed feed: {0}")]
    Hash(String),
    /// Putting the file in place failed.
    #[error("{0}")]
    Install(#[from] ndm_install::InstallError),
    /// Local file trouble (preferences, download folder).
    #[error("{0}")]
    Io(String),
}

impl UpdateError {
    /// The key the UI uses.
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::NotConfigured => ErrorKind::NotConfigured,
            Self::Network(_) | Self::Io(_) => ErrorKind::Network,
            Self::Signature(_) => ErrorKind::Signature,
            Self::Expired(_) => ErrorKind::Expired,
            Self::Downgrade { .. } => ErrorKind::Downgrade,
            Self::Malformed(_) => ErrorKind::Malformed,
            Self::Hash(_) => ErrorKind::Hash,
            Self::Install(_) => ErrorKind::Install,
        }
    }
}
