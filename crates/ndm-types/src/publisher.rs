//! Result of the checks NDM makes on a finished download against what its own site
//! publishes (`docs/file-checks.md`): a manifest the site signed, or a checksum file
//! next to the download. Pure data; the checking lives in `ndm-publisher`.
//!
//! The type and the receipt field keep their first names (`PublisherCheck`,
//! `receipt.publisher`) so receipts and clients of earlier builds keep working: the
//! wire change is additive (new `status` values; `not_listed` is read as `none`).

use serde::{Deserialize, Serialize};

/// Which of the two checks found something.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckSource {
    /// The site's signed manifest (`/.well-known/ndm-manifest.json`).
    #[default]
    SiteManifest,
    /// A checksum file published next to the download.
    ChecksumFile,
}

/// The outcome of the file checks. It is information only: a download is never
/// blocked, renamed or deleted because of it.
///
/// When both checks have something to say, one result is kept, in this order:
/// `mismatch`, `key_changed`, `check_failed` of a site NDM has a pinned key for (a
/// broken or missing manifest is not papered over by a checksum file), `site_signed`,
/// `checksum_match`, any other `check_failed`, `none`.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PublisherCheck {
    /// The file is listed, with these digests, in a manifest signed by the key this
    /// site's domain has been seen with (trust on first use). Says the file is what
    /// the site signed; not who the site is.
    SiteSigned {
        /// The site (`host`, or `host:port` for a non-default port).
        domain: String,
        /// Id of the key that signed the manifest.
        key_id: String,
        /// When NDM first saw this domain's key (Unix seconds).
        first_seen: i64,
    },
    /// The file matches a checksum published next to it on the same host.
    ChecksumMatch {
        /// The site.
        domain: String,
        /// `sha256` or `sha512`.
        algo: String,
        /// The checksum file that was read.
        source_url: String,
    },
    /// The site lists this file, but the file differs.
    Mismatch {
        /// The site.
        domain: String,
        /// Which check found it (absent in receipts of earlier builds).
        #[serde(default)]
        source: CheckSource,
        /// What differs, in words (for logs and `ndm info`).
        detail: String,
    },
    /// The site signs its manifest with a different key than the one NDM pinned and
    /// gave no handover from the old key. The new key is not trusted until the person
    /// says so.
    KeyChanged {
        /// The site.
        domain: String,
        /// Id of the key now in use (what "trust the new key" names).
        new_key_id: String,
    },
    /// A check could not be completed. Neutral: says nothing about the file.
    CheckFailed {
        /// The site.
        domain: String,
        /// Why, in words.
        reason: String,
    },
    /// Checked; nothing to report (no manifest, no checksum file, file not listed).
    /// Receipts of earlier builds wrote this as `not_listed`.
    #[serde(rename = "none", alias = "not_listed")]
    Nothing,
    /// Receipts of an earlier design (a key list kept by NDM) say `verified`. Read
    /// only; never written any more.
    Verified {
        /// Display name.
        publisher: String,
        /// Registered domain.
        domain: String,
        /// Id of the key that signed the manifest.
        key_id: String,
    },
}

impl PublisherCheck {
    /// Short stable tag (`site_signed`, `checksum_match`, `mismatch`, `key_changed`,
    /// `check_failed`, `none`, `verified`).
    pub fn tag(&self) -> &'static str {
        match self {
            PublisherCheck::SiteSigned { .. } => "site_signed",
            PublisherCheck::ChecksumMatch { .. } => "checksum_match",
            PublisherCheck::Mismatch { .. } => "mismatch",
            PublisherCheck::KeyChanged { .. } => "key_changed",
            PublisherCheck::CheckFailed { .. } => "check_failed",
            PublisherCheck::Nothing => "none",
            PublisherCheck::Verified { .. } => "verified",
        }
    }

    /// True for the results that earn the check mark: the file matches what its site
    /// published.
    pub fn is_match(&self) -> bool {
        matches!(
            self,
            PublisherCheck::SiteSigned { .. }
                | PublisherCheck::ChecksumMatch { .. }
                | PublisherCheck::Verified { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shape_is_tagged_by_status() {
        let v = PublisherCheck::SiteSigned {
            domain: "example.org".into(),
            key_id: "k1-abc".into(),
            first_seen: 1_767_225_600,
        };
        let s = serde_json::to_string(&v).expect("json");
        assert!(s.contains(r#""status":"site_signed""#), "{s}");
        let back: PublisherCheck = serde_json::from_str(&s).expect("parse");
        assert_eq!(back, v);
        let n = serde_json::to_string(&PublisherCheck::Nothing).expect("json");
        assert_eq!(n, r#"{"status":"none"}"#);
    }

    #[test]
    fn receipts_of_the_key_list_design_still_deserialize() {
        let p = |s: &str| serde_json::from_str::<PublisherCheck>(s).expect(s);
        assert_eq!(
            p(
                r#"{"status":"verified","publisher":"Example Org","domain":"example.org","key_id":"k1-x"}"#
            ),
            PublisherCheck::Verified {
                publisher: "Example Org".into(),
                domain: "example.org".into(),
                key_id: "k1-x".into()
            }
        );
        assert_eq!(p(r#"{"status":"not_listed"}"#), PublisherCheck::Nothing);
        assert_eq!(
            p(r#"{"status":"not_listed","domain":"example.org"}"#),
            PublisherCheck::Nothing
        );
        assert_eq!(
            p(
                r#"{"status":"mismatch","publisher":"Example Org","domain":"example.org","key_id":"k1-x","detail":"the SHA-256 differs from the manifest"}"#
            ),
            PublisherCheck::Mismatch {
                domain: "example.org".into(),
                source: CheckSource::SiteManifest,
                detail: "the SHA-256 differs from the manifest".into()
            }
        );
        assert_eq!(
            p(r#"{"status":"check_failed","domain":"example.org","reason":"it expired"}"#),
            PublisherCheck::CheckFailed {
                domain: "example.org".into(),
                reason: "it expired".into()
            }
        );
        assert!(p(r#"{"status":"verified","publisher":"x","domain":"d","key_id":"k"}"#).is_match());
    }

    #[test]
    fn only_matches_earn_the_check_mark() {
        let m = PublisherCheck::ChecksumMatch {
            domain: "d".into(),
            algo: "sha256".into(),
            source_url: "https://d/f.sha256".into(),
        };
        assert!(m.is_match());
        for c in [
            PublisherCheck::Nothing,
            PublisherCheck::KeyChanged {
                domain: "d".into(),
                new_key_id: "k".into(),
            },
            PublisherCheck::CheckFailed {
                domain: "d".into(),
                reason: "r".into(),
            },
        ] {
            assert!(!c.is_match(), "{c:?}");
        }
    }
}
