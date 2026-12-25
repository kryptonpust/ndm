//! `hf://` (Hugging Face) and `gh://` (GitHub releases) addresses.
//!
//! They are expanded *before* anything is submitted: each file becomes an ordinary
//! HTTPS job, pinned to a commit or release, with the SHA-256 the site publishes as its
//! expected digest. The engine knows nothing of them, so resuming, checking and the
//! cache work as for any other download.
//!
//! ```text
//! hf://ORG/NAME[@REVISION][/PATH]          a model; PATH is a file or a folder
//! hf://datasets/ORG/NAME...  hf://spaces/ORG/NAME...
//! gh://OWNER/REPO[@TAG][/ASSET]            a release (default: the latest)
//! ```
//!
//! A `/` inside a revision or tag is written `%2F`.

mod fetch;
mod github;
mod glob;
mod hf;
pub mod page;
mod spec;

use std::path::Path;
use std::time::Duration;

use ndm_types::{Destination, Digest, HashAlgo, JobRequest, Source, TypesError};
use reqwest::header::{AUTHORIZATION, HeaderMap};
use reqwest::{Client, StatusCode};
use url::Url;

pub use fetch::fetch;
pub use glob::matches as glob_matches;
pub use spec::{RepoKind, Spec};

/// Most files one address may expand to.
pub const MAX_FILES: usize = 5000;
/// Largest API answer read.
const MAX_BODY: usize = 32 << 20;

/// Why an address could not be expanded.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// The address is not written correctly.
    #[error("{0}")]
    BadAddress(String),
    /// The site says no such thing exists, or that it is not public.
    #[error("{0}")]
    NotFound(String),
    /// The site limits anonymous requests.
    #[error("{0}")]
    RateLimited(String),
    /// More files than [`MAX_FILES`].
    #[error("more than {MAX_FILES} files; name a folder or a file inside it")]
    TooMany,
    /// Anything else that went wrong while asking.
    #[error("{0}")]
    Failed(String),
    /// A file cannot be turned into a download.
    #[error(transparent)]
    Types(#[from] TypesError),
}

/// One file an address stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    /// Pinned download address.
    pub url: Url,
    /// Relative path with `/`, checked to be plain names only.
    pub path: String,
    /// Size in bytes.
    pub size: Option<u64>,
    /// SHA-256 the site publishes, if it does.
    pub sha256: Option<String>,
    /// Git's id of the file, for small Hugging Face files, which have no SHA-256.
    pub git_id: Option<String>,
    /// Request headers the download needs (a private file's credentials).
    pub headers: Vec<(String, String)>,
}

impl RemoteFile {
    /// The download of this file into `dir`, keeping its folders.
    pub fn request(&self, dir: &Path) -> Result<JobRequest, SourceError> {
        let mut dest = dir.to_path_buf();
        if let Some((folders, _)) = self.path.rsplit_once('/') {
            dest.extend(folders.split('/'));
        }
        let source = Source::Http {
            url: self.url.clone(),
        };
        let mut req = JobRequest::to_dir(source, dest.clone());
        req.dest = Destination::Dir { path: dest };
        req.headers.clone_from(&self.headers);
        if let Some(h) = &self.sha256 {
            req.expect = Some(Digest::new(HashAlgo::Sha256, h)?);
        } else if let Some(h) = &self.git_id {
            req.expect = Some(Digest::new(HashAlgo::GitSha1, h)?);
        }
        Ok(req)
    }
}

/// What an address stands for right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// The commit or release tag the files are pinned to.
    pub revision: String,
    /// The files, in the site's order.
    pub files: Vec<RemoteFile>,
}

impl Listing {
    /// Keep the files matching any `include` pattern (all, if there are none) and no
    /// `exclude` pattern. `*` matches any characters, `/` too; `?` matches one. A
    /// pattern without `/` is also tried on the file name alone.
    pub fn filter(&mut self, include: &[String], exclude: &[String]) {
        let hit = |patterns: &[String], path: &str| {
            let name = path.rsplit('/').next().unwrap_or(path);
            patterns
                .iter()
                .any(|p| glob_matches(p, path) || (!p.contains('/') && glob_matches(p, name)))
        };
        self.files
            .retain(|f| (include.is_empty() || hit(include, &f.path)) && !hit(exclude, &f.path));
    }
}

/// Where the APIs are and what to log in with.
#[derive(Debug, Clone)]
pub struct Config {
    /// `https://huggingface.co`, or a mirror of it.
    pub hf_endpoint: Url,
    /// `https://api.github.com`.
    pub github_api: Url,
    /// Hugging Face token; used only for what is not public.
    pub hf_token: Option<String>,
    /// GitHub token; also raises the API's rate limit.
    pub github_token: Option<String>,
}

impl Config {
    /// The public sites, `HF_ENDPOINT`, and tokens from `HF_TOKEN`, `GITHUB_TOKEN` or
    /// `GH_TOKEN`. Token files of other programs are never read.
    pub fn from_env() -> Result<Self, SourceError> {
        let var = |n: &str| std::env::var(n).ok().filter(|v| !v.trim().is_empty());
        let url = |n: &str, default: &str| {
            let v = var(n).unwrap_or_else(|| default.to_string());
            Url::parse(&v)
                .ok()
                .filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
                .ok_or_else(|| SourceError::BadAddress(format!("{n} is not a web address: {v}")))
        };
        Ok(Self {
            hf_endpoint: url("HF_ENDPOINT", "https://huggingface.co")?,
            github_api: url("NDM_GITHUB_API", "https://api.github.com")?,
            hf_token: var("HF_TOKEN"),
            github_token: var("GITHUB_TOKEN").or_else(|| var("GH_TOKEN")),
        })
    }
}

/// Asks the sites what an address stands for.
#[derive(Debug, Clone)]
pub struct Resolver {
    client: Client,
    cfg: Config,
}

/// An API answer that is not an error to give up on.
enum Answer {
    Ok {
        body: Vec<u8>,
        headers: HeaderMap,
    },
    /// 401, 403 or 404: not there, or not for everybody.
    Refused,
}

impl Resolver {
    /// A resolver with its own HTTP client.
    pub fn new(cfg: Config) -> Result<Self, SourceError> {
        let client = Client::builder()
            .user_agent(concat!("ndm/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| SourceError::Failed(e.to_string()))?;
        Ok(Self { client, cfg })
    }

    /// The files `spec` stands for.
    pub async fn list(&self, spec: &Spec) -> Result<Listing, SourceError> {
        match spec {
            Spec::HuggingFace {
                kind,
                repo,
                revision,
                path,
            } => {
                self.huggingface(*kind, repo, revision.as_deref(), path)
                    .await
            }
            Spec::GitHub { repo, tag, asset } => {
                self.github(repo, tag.as_deref(), asset.as_deref()).await
            }
        }
    }

    async fn get(&self, url: Url, token: Option<&str>) -> Result<Answer, SourceError> {
        let site = url.host_str().unwrap_or("the site").to_string();
        let failed = |e: reqwest::Error| {
            let why = if e.is_timeout() {
                "timed out"
            } else {
                "failed"
            };
            SourceError::Failed(format!("the request to {site} {why}: {}", e.without_url()))
        };
        let mut req = self.client.get(url);
        if let Some(t) = token {
            req = req.header(AUTHORIZATION, format!("Bearer {t}"));
        }
        let mut resp = req.send().await.map_err(failed)?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let spent = headers
            .get("x-ratelimit-remaining")
            .is_some_and(|v| v.as_bytes() == b"0");
        if status == StatusCode::TOO_MANY_REQUESTS || (status == StatusCode::FORBIDDEN && spent) {
            let github = self.cfg.github_api.host_str() == Some(&site);
            let name = if github { "GITHUB_TOKEN" } else { "HF_TOKEN" };
            return Err(SourceError::RateLimited(format!(
                "{site} limits how often it can be asked; set {name} for a higher limit, or try again later"
            )));
        }
        if matches!(status.as_u16(), 401 | 403 | 404) {
            return Ok(Answer::Refused);
        }
        if !status.is_success() {
            return Err(SourceError::Failed(format!(
                "{site} answered HTTP {status}"
            )));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(SourceError::Failed(format!(
                    "{site} sent too long an answer"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Answer::Ok { body, headers })
    }
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, SourceError> {
    serde_json::from_slice(body)
        .map_err(|e| SourceError::Failed(format!("the site's answer was not understood: {e}")))
}

/// True for a relative path of plain names that is safe on every system: a listing
/// comes from the network and decides where files are written.
fn is_plain_path(p: &str) -> bool {
    p.len() <= 1024 && p.split('/').all(is_plain_name)
}

fn is_plain_name(n: &str) -> bool {
    let stem = n.split('.').next().unwrap_or(n).to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    !n.is_empty()
        && n.len() <= 255
        && !device
        && !n.ends_with(['.', ' '])
        && !n.chars().any(|c| {
            c.is_control()
                || "\\/:*?\"<>|".contains(c)
                // These reorder text and can disguise an extension.
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

/// `url` with `segments` appended, each percent-encoded as one segment.
fn join<'a>(url: &Url, segments: impl IntoIterator<Item = &'a str>) -> Url {
    let mut u = url.clone();
    if let Ok(mut p) = u.path_segments_mut() {
        p.pop_if_empty().extend(segments);
    }
    u
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_from_the_network_must_be_plain() {
        for ok in [
            "a",
            "a/b.txt",
            ".gitattributes",
            "x y/z-1.bin",
            "ünï/ç",
            "COMET.md",
        ] {
            assert!(is_plain_path(ok), "{ok}");
        }
        for bad in [
            "",
            "a\u{202e}gpj.exe",
            "a\u{2066}b",
            "/etc/passwd",
            "../x",
            "a/../b",
            "a//b",
            "a/",
            "C:/x",
            "a\\b",
            "nul",
            "Aux.txt",
            "a/com1.log",
            "x\n",
            "trailing.",
            "trailing ",
            ".",
            "a/./b",
            "x:y",
        ] {
            assert!(!is_plain_path(bad), "{bad:?}");
        }
    }

    #[test]
    fn filters() {
        let file = |p: &str| RemoteFile {
            url: Url::parse("https://x/").expect("url"),
            path: p.into(),
            size: None,
            sha256: None,
            git_id: None,
            headers: vec![],
        };
        let names = |include: &[&str], exclude: &[&str]| {
            let mut l = Listing {
                revision: String::new(),
                files: ["a.json", "sub/b.json", "sub/c.bin"].map(file).to_vec(),
            };
            let own = |v: &[&str]| v.iter().map(ToString::to_string).collect::<Vec<_>>();
            l.filter(&own(include), &own(exclude));
            l.files.into_iter().map(|f| f.path).collect::<Vec<_>>()
        };
        assert_eq!(names(&[], &[]).len(), 3);
        assert_eq!(names(&["*.json"], &[]), ["a.json", "sub/b.json"]);
        assert_eq!(names(&["b.json"], &[]), ["sub/b.json"]);
        assert_eq!(names(&["sub/*"], &["*.bin"]), ["sub/b.json"]);
        assert_eq!(names(&["nope"], &[]).len(), 0);
    }

    #[test]
    fn a_request_keeps_folders_and_the_digest() {
        let f = RemoteFile {
            url: Url::parse("https://x/f").expect("url"),
            path: "sub/dir/f".into(),
            size: Some(1),
            sha256: Some("ab".repeat(32)),
            git_id: None,
            headers: vec![("Authorization".into(), "Bearer t".into())],
        };
        let r = f.request(Path::new("/tmp/out")).expect("request");
        assert_eq!(
            r.dest,
            Destination::Dir {
                path: "/tmp/out/sub/dir".into()
            }
        );
        assert_eq!(r.expect.expect("digest").hex, "ab".repeat(32));
        assert_eq!(r.headers.len(), 1);
    }
}
