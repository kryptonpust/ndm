//! Comparing a finished download with a verified manifest.

use url::Url;

use crate::types::FileEntry;
use crate::verify::VerifiedManifest;

/// The finished download, as the engine knows it.
#[derive(Clone, Copy)]
pub struct Download<'a> {
    /// The URL the user asked for.
    pub requested_url: &'a Url,
    /// The URL after redirects, if different.
    pub final_url: Option<&'a Url>,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256, lower-case hex; empty when not computed yet (`sha512` is asked for it).
    pub sha256: &'a str,
    /// BLAKE3, lower-case hex; empty when not computed yet.
    pub blake3: &'a str,
    /// Where to get digests that are computed only when something is there to compare
    /// them with: the SHA-512, and the other two when they are empty above.
    pub sha512: Option<&'a dyn crate::checksums::Sha512Source>,
}

impl Download<'_> {
    /// SHA-256 and BLAKE3: the known ones, or computed now.
    pub(crate) async fn digests(&self) -> Result<(String, String), String> {
        if !self.sha256.is_empty() && !self.blake3.is_empty() {
            return Ok((self.sha256.to_string(), self.blake3.to_string()));
        }
        match self.sha512 {
            Some(src) => src.sha256_and_blake3().await,
            None => Err("the file's checksums are not known".into()),
        }
    }
}

/// True when the digests can change what [`match_download`] says. Without an entry of
/// this size there is nothing to compare, and the file need not be read.
pub(crate) fn digests_matter(m: &VerifiedManifest, d: &Download<'_>) -> bool {
    m.files.iter().any(|e| e.size == d.size)
}

/// How the download relates to the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    /// Some entry has this size, SHA-256 and BLAKE3.
    Verified,
    /// An entry lists this URL but the file differs; says what.
    Mismatch(String),
    /// Nothing in the manifest identifies this file.
    NotListed,
}

/// True when `url` is on the same host and port as `origin` (the site the manifest
/// came from).
fn same_site(url: &Url, origin: &Url) -> bool {
    url.host_str().map(str::to_ascii_lowercase) == origin.host_str().map(str::to_ascii_lowercase)
        && url.port_or_known_default() == origin.port_or_known_default()
}

fn same_url(a: &Url, b: &str) -> bool {
    Url::parse(b).is_ok_and(|b| {
        let mut a = a.clone();
        let mut b = b;
        a.set_fragment(None);
        b.set_fragment(None);
        a == b
    })
}

fn lists_url(e: &FileEntry, origin: &Url, url: &Url) -> bool {
    e.path
        .as_deref()
        .is_some_and(|p| same_site(url, origin) && url.path() == p)
        || e.url
            .iter()
            .chain(e.mirrors.iter())
            .any(|u| same_url(url, u))
}

/// Digests decide: any entry with the same size and both digests verifies the file,
/// whatever URL it came from. A mismatch needs positive identification: an entry that
/// lists the requested (or final) URL while the bytes differ.
pub fn match_download(m: &VerifiedManifest, d: &Download<'_>) -> Match {
    if m.files
        .iter()
        .any(|e| e.size == d.size && e.sha256 == d.sha256 && e.blake3 == d.blake3)
    {
        return Match::Verified;
    }
    let urls = [Some(d.requested_url), d.final_url];
    let listed = m.files.iter().find(|e| {
        urls.iter()
            .flatten()
            .any(|u| lists_url(e, d.requested_url, u))
    });
    match listed {
        None => Match::NotListed,
        Some(e) => {
            let detail = if e.size != d.size {
                format!(
                    "the manifest lists {} bytes, the file has {}",
                    e.size, d.size
                )
            } else if e.sha256 != d.sha256 {
                "the SHA-256 differs from the manifest".to_string()
            } else {
                "the BLAKE3 digest differs from the manifest".to_string()
            };
            Match::Mismatch(detail)
        }
    }
}
