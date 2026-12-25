//! `RequestKey`: idempotency key derived from a normalised request (architecture §4.2).

use std::fmt;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::job::{Destination, JobRequest, Source};

/// `blake3(normalised(source, dest, expect, client_key))`, hex encoded.
///
/// Headers and policy are deliberately **not** part of the key: the same file
/// requested with a different speed cap or referer is the same request.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestKey(String);

impl RequestKey {
    /// Compute the key for a request.
    pub fn of(req: &JobRequest) -> Self {
        // Canonical form: a version tag plus length-prefixed fields, so no
        // field can bleed into the next and nothing depends on `Debug` output.
        let field = |name: &str, value: &str| format!("{name}={}:{value}\n", value.len());
        let canonical = [
            "ndm-request-v1\n".to_string(),
            field(
                "source",
                &match &req.source {
                    Source::Http { url } => format!("http:{}", normalise_url(url)),
                    Source::Hls { url, height, .. } => hls_form(url, *height),
                    Source::Torrent { info_hash, .. } => format!("torrent:{info_hash}"),
                },
            ),
            field(
                "dest",
                &match &req.dest {
                    Destination::Dir { path } => {
                        format!("dir:{}", normalise_path(path).to_string_lossy())
                    }
                    Destination::File { path } => {
                        format!("file:{}", normalise_path(path).to_string_lossy())
                    }
                    Destination::CacheOnly => "cache".to_string(),
                },
            ),
            field(
                "expect",
                &req.expect
                    .as_ref()
                    .map_or_else(|| "-".to_string(), ToString::to_string),
            ),
            field(
                "client_key",
                &req.client_key
                    .as_ref()
                    .map_or_else(|| "-".to_string(), |k| format!("some:{k}")),
            ),
        ]
        .concat();
        Self(blake3::hash(canonical.as_bytes()).to_hex().to_string())
    }

    /// Hex string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Wrap a stored hex string.
    pub fn from_stored(s: String) -> Self {
        Self(s)
    }
}

impl fmt::Display for RequestKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Key of the dedup index (`sources` table): the normalised source only, so
/// the same URL requested into a different destination hits the same blob.
pub fn source_key(source: &Source) -> String {
    let canonical = match source {
        Source::Http { url } => format!("ndm-source-v1\nhttp:{}", normalise_url(url)),
        Source::Hls { url, height, .. } => format!("ndm-source-v1\n{}", hls_form(url, *height)),
        Source::Torrent { info_hash, .. } => format!("ndm-source-v1\ntorrent:{info_hash}"),
    };
    blake3::hash(canonical.as_bytes()).to_hex().to_string()
}

/// The quality is part of what is asked for: another height is another file.
fn hls_form(url: &Url, height: Option<u32>) -> String {
    let height = height.map_or_else(|| "best".to_string(), |h| h.to_string());
    format!("hls:{height}:{}", normalise_url(url))
}

/// Normalise a URL: the `url` crate already lower-cases scheme and host,
/// removes default ports, resolves dot segments and percent-encodes; on top
/// we drop the fragment and an empty query, and make an empty path `/`.
pub(crate) fn normalise_url(url: &Url) -> String {
    let mut u = url.clone();
    u.set_fragment(None);
    if u.query() == Some("") {
        u.set_query(None);
    }
    if u.path().is_empty() {
        u.set_path("/");
    }
    u.to_string()
}

/// Lexical path clean-up: drop `.` components and trailing separators.
/// `..` is kept (resolving it needs the filesystem, and the key must not).
fn normalise_path(p: &Path) -> PathBuf {
    p.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::{Digest, HashAlgo};

    fn req(url: &str) -> JobRequest {
        JobRequest::http_to_dir(url, "/data/dl").expect("valid request")
    }

    fn key(url: &str) -> RequestKey {
        RequestKey::of(&req(url))
    }

    #[test]
    fn host_case_default_port_and_fragment_are_ignored() {
        let a = key("http://Example.COM:80/a/b.bin#frag");
        let b = key("http://example.com/a/b.bin");
        assert_eq!(a, b);
        assert_eq!(
            key("https://example.com:443/x"),
            key("https://example.com/x")
        );
    }

    #[test]
    fn dot_segments_and_empty_query_are_normalised() {
        assert_eq!(
            key("https://example.com/a/./b/../c.bin?"),
            key("https://example.com/a/c.bin")
        );
        assert_eq!(key("https://example.com"), key("https://example.com/"));
    }

    #[test]
    fn query_and_path_case_are_significant() {
        assert_ne!(key("https://e.com/a?x=1"), key("https://e.com/a?x=2"));
        assert_ne!(key("https://e.com/A"), key("https://e.com/a"));
        assert_ne!(
            key("https://e.com/a?x=1&y=2"),
            key("https://e.com/a?y=2&x=1")
        );
    }

    #[test]
    fn dest_expect_and_client_key_change_the_key() {
        let base = req("https://e.com/f");
        let mut other = base.clone();
        other.dest = Destination::File {
            path: "/data/dl".into(),
        };
        assert_ne!(RequestKey::of(&base), RequestKey::of(&other));

        let mut other = base.clone();
        other.expect = Some(Digest::new(HashAlgo::Sha256, &"ab".repeat(32)).expect("digest"));
        assert_ne!(RequestKey::of(&base), RequestKey::of(&other));

        let mut other = base.clone();
        other.client_key = Some("run-1".into());
        assert_ne!(RequestKey::of(&base), RequestKey::of(&other));
    }

    #[test]
    fn headers_and_policy_do_not_change_the_key() {
        let base = req("https://e.com/f");
        let mut other = base.clone();
        other
            .headers
            .push(("Referer".into(), "https://r.example".into()));
        other.policy.connections = 2;
        other.policy.max_bytes_per_sec = Some(1000);
        assert_eq!(RequestKey::of(&base), RequestKey::of(&other));
    }

    #[test]
    fn dest_path_is_cleaned_lexically() {
        let mut a = req("https://e.com/f");
        a.dest = Destination::Dir {
            path: "/data/./dl/".into(),
        };
        assert_eq!(RequestKey::of(&a), RequestKey::of(&req("https://e.com/f")));
    }

    #[test]
    fn digest_case_is_normalised() {
        let lower = Digest::new(HashAlgo::Blake3, &"ab".repeat(32)).expect("digest");
        let upper = Digest::new(HashAlgo::Blake3, &"AB".repeat(32)).expect("digest");
        assert_eq!(lower, upper);
        assert!(Digest::new(HashAlgo::Sha256, "zz").is_err());
    }

    #[test]
    fn key_is_stable() {
        // Guards against accidental changes to the canonical form, which would
        // silently break idempotency for persisted jobs.
        let k = key("https://example.com/file.bin");
        // The folder is part of it, written as the system writes it.
        let want = if cfg!(windows) {
            "a45de7e3317ac66d28c45ae1d8b63846a2d9ed4425402f361a052249070952d2"
        } else {
            "8a98a20b308fcf1a3386efc87b31a90581ed01952d80c41c324a4bda1aa7f1e2"
        };
        assert_eq!(k.as_str(), want);
    }

    #[test]
    fn rejects_non_http_schemes() {
        assert!(Source::http("ftp://example.com/x").is_err());
        assert!(Source::hls("file:///x.m3u8", None).is_err());
        let key = |h| {
            let source = Source::hls("https://e.com/x.m3u8", h).expect("source");
            RequestKey::of(&JobRequest::to_dir(source, "/tmp"))
        };
        assert_ne!(key(None), key(Some(720)));
        assert_ne!(
            key(None),
            RequestKey::of(&JobRequest::http_to_dir("https://e.com/x.m3u8", "/tmp").expect("r"))
        );
        assert!(Source::http("not a url").is_err());
    }
}
