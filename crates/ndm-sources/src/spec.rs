//! Reading `hf://` and `gh://` addresses.

use percent_encoding::percent_decode_str;

use crate::{SourceError, is_plain_path};

/// What kind of Hugging Face repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoKind {
    /// A model (the default).
    Model,
    /// `datasets/...`
    Dataset,
    /// `spaces/...`
    Space,
}

/// A parsed address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spec {
    /// `hf://...`
    HuggingFace {
        /// Model, dataset or space.
        kind: RepoKind,
        /// `org/name`.
        repo: String,
        /// Branch, tag or commit (default `main`).
        revision: Option<String>,
        /// File or folder inside; empty: everything.
        path: String,
    },
    /// `gh://...`
    GitHub {
        /// `owner/repo`.
        repo: String,
        /// Release tag (default: the latest release).
        tag: Option<String>,
        /// Asset name or pattern.
        asset: Option<String>,
    },
}

impl Spec {
    /// `None` when `s` is some other kind of address.
    pub fn parse(s: &str) -> Option<Result<Self, SourceError>> {
        let s = s.trim();
        let (scheme, rest) = s.split_once("://")?;
        match scheme.to_ascii_lowercase().as_str() {
            "hf" => Some(huggingface(rest)),
            "gh" => Some(github(rest)),
            _ => None,
        }
    }
}

fn bad(why: &str) -> SourceError {
    SourceError::BadAddress(why.to_string())
}

/// `first/second[@version]` and what follows.
fn repo_and_rest(s: &str) -> Option<(String, Option<String>, &str)> {
    let (first, s) = s.split_once('/')?;
    let (second, rest) = s.split_once('/').unwrap_or((s, ""));
    let (name, version) = match second.split_once('@') {
        Some((n, v)) => (
            n,
            Some(percent_decode_str(v).decode_utf8().ok()?.into_owned()),
        ),
        None => (second, None),
    };
    let plain = |p: &str| {
        !p.is_empty()
            && p.len() <= 100
            && p.chars().any(|c| c != '.')
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    let version_ok = version
        .as_deref()
        .is_none_or(|v| !v.is_empty() && !v.chars().any(char::is_control));
    (plain(first) && plain(name) && version_ok).then(|| (format!("{first}/{name}"), version, rest))
}

fn huggingface(s: &str) -> Result<Spec, SourceError> {
    let (kind, s) = match s.split_once('/') {
        Some(("datasets", r)) => (RepoKind::Dataset, r),
        Some(("spaces", r)) => (RepoKind::Space, r),
        Some(("models", r)) => (RepoKind::Model, r),
        _ => (RepoKind::Model, s),
    };
    let (repo, revision, path) = repo_and_rest(s)
        .ok_or_else(|| bad("expected hf://ORG/NAME[@REVISION][/PATH], for example hf://openai-community/gpt2/config.json"))?;
    let path = path.trim_end_matches('/');
    if !path.is_empty() && !is_plain_path(path) {
        return Err(bad("the path inside the repository is not a plain path"));
    }
    Ok(Spec::HuggingFace {
        kind,
        repo,
        revision,
        path: path.to_string(),
    })
}

fn github(s: &str) -> Result<Spec, SourceError> {
    let usage = "expected gh://OWNER/REPO[@TAG][/ASSET], for example gh://BurntSushi/ripgrep/*x86_64*linux*";
    let (repo, tag, asset) = repo_and_rest(s).ok_or_else(|| bad(usage))?;
    if asset.contains('/') {
        return Err(bad(usage));
    }
    Ok(Spec::GitHub {
        repo,
        tag,
        asset: (!asset.is_empty()).then(|| asset.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hf(s: &str) -> (RepoKind, String, Option<String>, String) {
        match Spec::parse(s).expect("hf").expect("ok") {
            Spec::HuggingFace {
                kind,
                repo,
                revision,
                path,
            } => (kind, repo, revision, path),
            o @ Spec::GitHub { .. } => panic!("{o:?}"),
        }
    }

    #[test]
    fn huggingface_addresses() {
        assert_eq!(
            hf("hf://org/name"),
            (RepoKind::Model, "org/name".into(), None, String::new())
        );
        assert_eq!(
            hf("HF://datasets/o/n@refs%2Fpr%2F1/a/b.txt"),
            (
                RepoKind::Dataset,
                "o/n".into(),
                Some("refs/pr/1".into()),
                "a/b.txt".into()
            )
        );
        assert_eq!(hf("hf://o/n@v1/dir/").3, "dir");
        for s in [
            "hf://",
            "hf://gpt2",
            "hf://o/n@",
            "hf://o/n/../x",
            "hf://o/..",
            "hf://a b/c",
        ] {
            assert!(Spec::parse(s).expect("hf").is_err(), "{s}");
        }
    }

    #[test]
    fn github_addresses() {
        assert_eq!(
            Spec::parse("gh://o/r@v1.0/tool-*.zip")
                .expect("gh")
                .expect("ok"),
            Spec::GitHub {
                repo: "o/r".into(),
                tag: Some("v1.0".into()),
                asset: Some("tool-*.zip".into())
            }
        );
        assert!(Spec::parse("gh://o").expect("gh").is_err());
        assert!(Spec::parse("gh://o/r/a/b").expect("gh").is_err());
        assert!(Spec::parse("https://github.com/o/r").is_none());
        assert!(Spec::parse("magnet:?xt=urn:btih:x").is_none());
    }
}
