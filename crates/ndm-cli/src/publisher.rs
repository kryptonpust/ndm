//! Words for the file checks (`ndm info`, `ndm verify`): what the site's signed manifest
//! or a checksum file beside the download said about the file.

use ndm_types::PublisherCheck;

const LABEL: &str = "check      ";
const MORE: &str = "           ";

/// "today", "1 day ago", "12 days ago" for a Unix time.
fn ago(first_seen: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    match (now - first_seen).max(0) / 86_400 {
        0 => "today".to_string(),
        1 => "1 day ago".to_string(),
        n => format!("{n} days ago"),
    }
}

/// Lines for `ndm info` / `ndm verify`, each starting with the `check` label. `id` is
/// the job id as the person types it (for the command that trusts a new key). Nothing
/// is printed for "nothing to report"; `ndm verify` says that itself.
pub fn lines(check: &PublisherCheck, id: &str) -> Vec<String> {
    match check {
        PublisherCheck::SiteSigned {
            domain,
            key_id,
            first_seen,
        } => vec![
            format!("{LABEL}ok: signed by {domain}. The file matches what the site itself signed."),
            format!(
                "{MORE}(key {key_id}, first seen {}; this shows the file is from {domain}'s own signing key, not who {domain} is)",
                ago(*first_seen)
            ),
        ],
        PublisherCheck::Verified { domain, .. } => {
            vec![format!("{LABEL}ok: signed by {domain}")]
        }
        PublisherCheck::ChecksumMatch {
            domain,
            algo,
            source_url,
        } => vec![
            format!(
                "{LABEL}ok: matches the {} published next to it on {domain}",
                algo_label(algo)
            ),
            format!("{MORE}({source_url})"),
        ],
        PublisherCheck::Mismatch { domain, detail, .. } => vec![
            format!(
                "{LABEL}MISMATCH: this file doesn't match what {domain} published. \
                 Don't open it; download it again from {domain}."
            ),
            format!("{MORE}({detail})"),
        ],
        PublisherCheck::KeyChanged { domain, new_key_id } => vec![
            format!(
                "{LABEL}{domain}'s signing key changed without a handover; NDM didn't trust the new key."
            ),
            format!(
                "{MORE}If you expected this, trust it: ndm verify {id} --trust-new-key {new_key_id}"
            ),
        ],
        PublisherCheck::CheckFailed { domain, reason } => vec![format!(
            "{LABEL}couldn't check this file with {domain} ({reason}); this says nothing about the file"
        )],
        PublisherCheck::Nothing => Vec::new(),
    }
}

fn algo_label(algo: &str) -> &'static str {
    if algo == "sha512" {
        "SHA-512"
    } else {
        "SHA-256"
    }
}

/// Check lines of a receipt (empty when it was not checked or nothing was found).
pub fn lines_of(r: &ndm_types::Receipt) -> Vec<String> {
    let id = r.job_id.to_string();
    let short = id.get(..8).unwrap_or(&id);
    r.publisher
        .as_ref()
        .map(|c| lines(c, short))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mismatch_says_what_to_do() {
        let l = lines(
            &PublisherCheck::Mismatch {
                domain: "example.org".into(),
                source: ndm_types::CheckSource::ChecksumFile,
                detail: "the SHA-256 in SHA256SUMS is 1111…, this file's is 9f2c…".into(),
            },
            "abcd1234",
        );
        assert!(l[0].contains("Don't open it; download it again from example.org"));
    }

    #[test]
    fn a_changed_key_says_how_to_trust_it() {
        let l = lines(
            &PublisherCheck::KeyChanged {
                domain: "example.org".into(),
                new_key_id: "k1-abc".into(),
            },
            "abcd1234",
        );
        assert!(l[0].contains("changed without a handover"));
        assert!(l[1].contains("ndm verify abcd1234 --trust-new-key k1-abc"));
    }

    #[test]
    fn signed_by_says_what_it_does_not_prove() {
        let l = lines(
            &PublisherCheck::SiteSigned {
                domain: "example.org".into(),
                key_id: "k1-abc".into(),
                first_seen: 0,
            },
            "x",
        );
        assert!(l[0].contains("signed by example.org"));
        assert!(l[1].contains("not who example.org is"));
        assert!(lines(&PublisherCheck::Nothing, "x").is_empty());
    }
}
