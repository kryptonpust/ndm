//! The NDM updater (M1 item 8; design and library choice in `docs/updater.md`).
//!
//! - [`feed`]: the signed feed, Ed25519 + ML-DSA-65, both required, under a key that is
//!   not the publisher root key. [`UPDATE_KEYS`] is **empty** until the maintainers
//!   generate the update key: with no key the updater refuses to start and never opens
//!   a connection (fail closed), the same pattern as the publisher root key.
//! - [`Updater`]: at most one check a day (plus jitter) or on demand, the artifact
//!   downloaded and verified (size, SHA-256, BLAKE3) before anything is installed.
//! - Installing is `ndm-install`: AppImage replace-and-relaunch, Windows installer,
//!   macOS bundle swap; `.deb`/Flatpak installs are updated by their package manager.
//!
//! No telemetry: a check is one `GET <feed>/<channel>.json` carrying only
//! `User-Agent: ndm/<version>`; no identifiers, no cookies, no body.

mod channel;
mod error;
pub mod feed;
mod hybrid;
mod updater;

pub use channel::{CHECK_INTERVAL_SECS, Channel, JITTER_SECS, Prefs, RETRY_SECS};
pub use error::{ErrorKind, UpdateError};
pub use feed::{Artifact, FeedBody, FeedCheck, SCHEMA_FEED, VerifiedFeed, sign_feed, verify_feed};
pub use ndm_install::{InstallError, InstallKind, Installed, Relaunch};
pub use semver::Version;
pub use updater::{CheckResult, Config, HowToUpdate, Release, Updater};

use ndm_publisher::PublicKeys;

/// Public halves of the update keys, `(ed25519, ml_dsa_65)` base64url strings.
/// **EMPTY: placeholder.** The maintainers generate the update key offline
/// (`ndm-release keygen`) and put its public halves here before the first release;
/// until then no feed can verify and updating is switched off.
pub const UPDATE_KEYS: &[(&str, &str)] = &[];

/// Where feeds live: `<base>/stable.json`, `<base>/beta.json`. **Placeholder** on the
/// reserved `.invalid` top-level domain, so it can never be contacted by accident.
pub const DEFAULT_FEED_BASE: &str = "https://updates.ndm.invalid/ndm";

/// The built-in update keys.
pub fn builtin_keys() -> Result<Vec<PublicKeys>, UpdateError> {
    UPDATE_KEYS
        .iter()
        .map(|(e, m)| PublicKeys::from_b64(e, m))
        .collect::<Result<_, _>>()
        .map_err(|e| UpdateError::Malformed(e.to_string()))
}

/// Now as Unix seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreleased_tree_has_no_update_key_and_is_off() {
        assert!(UPDATE_KEYS.is_empty());
        assert!(builtin_keys().expect("keys").is_empty());
        assert!(DEFAULT_FEED_BASE.starts_with("https://"));
    }
}
