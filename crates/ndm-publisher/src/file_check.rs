//! Both checks together: the site manifest and the checksum file, run at the same
//! time, folded into the one result a receipt keeps.

use std::sync::Arc;
use std::time::Duration;

use ndm_types::{CheckSource, PublisherCheck};

use crate::check::{Clock, Fetcher, PinStore, SerialStore, SiteChecker, SiteOutcome, system_now};
use crate::checksums::{SumsChecker, SumsOutcome, domain_for};
use crate::matching::Download;

/// The manifest check gets this long, whatever the host does.
pub const SITE_DEADLINE: Duration = Duration::from_secs(20);
/// The requests of the checksum-file check (up to four) get this long in all.
pub const SUMS_DEADLINE: Duration = Duration::from_secs(30);

/// What to run.
#[derive(Debug, Clone, Default)]
pub struct CheckOptions {
    /// Run the site-manifest check (`checks.site_manifest`).
    pub site_manifest: bool,
    /// Run the checksum-file check (`checks.checksum_files`).
    pub checksum_files: bool,
    /// A person asked: ignore the 24 h memory of missing files and report fetch trouble.
    pub force: bool,
    /// The key id the person agreed to trust after a key change.
    pub trust_new_key: Option<String>,
}

/// Runs the file checks of finished downloads.
pub struct FileChecker {
    site: SiteChecker,
    sums: SumsChecker,
}

impl FileChecker {
    /// A checker using the system clock.
    pub fn new(
        fetcher: Arc<dyn Fetcher>,
        serials: Arc<dyn SerialStore>,
        pins: Arc<dyn PinStore>,
    ) -> Self {
        Self::with_clock(fetcher, serials, pins, Arc::new(system_now))
    }

    /// A checker with an injected clock (Unix seconds).
    pub fn with_clock(
        fetcher: Arc<dyn Fetcher>,
        serials: Arc<dyn SerialStore>,
        pins: Arc<dyn PinStore>,
        clock: Clock,
    ) -> Self {
        Self {
            site: SiteChecker::new(fetcher.clone(), serials, pins, clock.clone()),
            sums: SumsChecker::new(fetcher, clock),
        }
    }

    /// Check a finished download. Never an error and never blocks anything: every
    /// outcome is a [`PublisherCheck`] (`Nothing` when there is nothing to say).
    pub async fn check(&self, d: &Download<'_>, o: &CheckOptions) -> PublisherCheck {
        let site = async {
            if !o.site_manifest {
                return SiteOutcome::Nothing;
            }
            let manifest = tokio::time::timeout(
                SITE_DEADLINE,
                self.site.manifest(d, o.force, o.trust_new_key.as_deref()),
            )
            .await;
            match manifest {
                Ok(Ok(m)) => SiteChecker::compare(d, m).await,
                Ok(Err(outcome)) => outcome,
                Err(_) => SiteOutcome::Failed {
                    reason: "the check took too long".into(),
                    // Fail loud: a slow answer must not let a checksum file stand in for a
                    // manifest that may exist.
                    pinned: true,
                },
            }
        };
        let sums = async {
            if !o.checksum_files {
                return SumsOutcome::Nothing;
            }
            // The deadline is inside: it covers the requests, not the re-read of the file.
            self.sums.check(d, o.force).await
        };
        let (site, sums) = tokio::join!(site, sums);
        combine(domain_for(d), site, sums)
    }
}

/// Fold the two outcomes into one result. Order: mismatch (either check), key changed,
/// a failed manifest check of a site NDM has a pinned key for, signed by the site,
/// checksum match, any other failure, nothing. The pinned failure outranks a matching
/// checksum file: whoever controls a pinned site's server can break its manifest and
/// publish a checksum for another file.
pub fn combine(domain: String, site: SiteOutcome, sums: SumsOutcome) -> PublisherCheck {
    if let SiteOutcome::Mismatch(detail) = site {
        return PublisherCheck::Mismatch {
            domain,
            source: CheckSource::SiteManifest,
            detail,
        };
    }
    if let SumsOutcome::Mismatch(detail) = sums {
        return PublisherCheck::Mismatch {
            domain,
            source: CheckSource::ChecksumFile,
            detail,
        };
    }
    match (site, sums) {
        (SiteOutcome::KeyChanged { new_key_id }, _) => {
            PublisherCheck::KeyChanged { domain, new_key_id }
        }
        (
            SiteOutcome::Failed {
                reason,
                pinned: true,
            },
            _,
        ) => PublisherCheck::CheckFailed { domain, reason },
        (SiteOutcome::Signed { key_id, first_seen }, _) => PublisherCheck::SiteSigned {
            domain,
            key_id,
            first_seen,
        },
        (_, SumsOutcome::Match { algo, source_url }) => PublisherCheck::ChecksumMatch {
            domain,
            algo: algo.to_string(),
            source_url,
        },
        (SiteOutcome::Failed { reason, .. }, _) | (_, SumsOutcome::Failed(reason)) => {
            PublisherCheck::CheckFailed { domain, reason }
        }
        _ => PublisherCheck::Nothing,
    }
}
