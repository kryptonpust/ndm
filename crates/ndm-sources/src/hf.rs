//! Hugging Face: a revision becomes its commit, then the tree is read page by page.

use reqwest::header::{AUTHORIZATION, HeaderMap, LINK};
use serde::Deserialize;
use url::Url;

use crate::{
    Answer, Listing, MAX_FILES, RemoteFile, RepoKind, Resolver, SourceError, is_plain_path, join,
    parse,
};

#[derive(Deserialize)]
struct Info {
    sha: String,
    #[serde(default)]
    private: bool,
    /// `false`, `"auto"` or `"manual"`.
    #[serde(default)]
    gated: serde_json::Value,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: String,
    path: String,
    #[serde(default)]
    size: u64,
    /// Git id: of the file or, with `lfs`, of the pointer that stands for it.
    #[serde(default)]
    oid: String,
    lfs: Option<Lfs>,
}

#[derive(Deserialize)]
struct Lfs {
    oid: String,
}

impl RepoKind {
    fn api(self) -> &'static str {
        match self {
            RepoKind::Model => "models",
            RepoKind::Dataset => "datasets",
            RepoKind::Space => "spaces",
        }
    }
}

impl Resolver {
    pub(crate) async fn huggingface(
        &self,
        kind: RepoKind,
        repo: &str,
        revision: Option<&str>,
        path: &str,
    ) -> Result<Listing, SourceError> {
        let base = &self.cfg.hf_endpoint;
        let names = || repo.split('/');
        let api = join(base, ["api", kind.api()].into_iter().chain(names()));
        let wanted = revision.unwrap_or("main");
        let missing = || {
            SourceError::NotFound(format!(
                "Hugging Face has no public {} {repo} with a revision {wanted}; \
                 if it is private or needs approval, set HF_TOKEN",
                match kind {
                    RepoKind::Model => "model",
                    RepoKind::Dataset => "dataset",
                    RepoKind::Space => "space",
                }
            ))
        };

        // Ask without the token first: most things are public and need none.
        let url = join(&api, ["revision", wanted]);
        let mut token = None;
        let body = match self.get(url.clone(), None).await? {
            Answer::Ok { body, .. } => body,
            Answer::Refused => {
                token = self.cfg.hf_token.as_deref();
                match self.get(url, Some(token.ok_or_else(missing)?)).await? {
                    Answer::Ok { body, .. } => body,
                    Answer::Refused => return Err(missing()),
                }
            }
        };
        let info: Info = parse(&body)?;
        if info.sha.is_empty() || !info.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(SourceError::Failed(
                "Hugging Face named no commit for this revision".into(),
            ));
        }
        if info.private
            || !matches!(
                info.gated,
                serde_json::Value::Bool(false) | serde_json::Value::Null
            )
        {
            token = self.cfg.hf_token.as_deref();
            if token.is_none() {
                return Err(SourceError::NotFound(format!(
                    "{repo} needs an account that was granted access; set HF_TOKEN to its token"
                )));
            }
        }

        let tree = join(&api, ["tree", &info.sha]);
        let mut entries = Vec::new();
        let folder = join(&tree, path.split('/').filter(|s| !s.is_empty()));
        if !self.tree(folder, true, token, &mut entries).await? {
            // Not a folder: look for the file in the folder that holds it.
            let parent = path.rsplit_once('/').map_or("", |(p, _)| p);
            let url = join(&tree, parent.split('/').filter(|s| !s.is_empty()));
            self.tree(url, false, token, &mut entries).await?;
            entries.retain(|e| e.path == path);
        }
        let headers = token.map_or_else(Vec::new, |t| {
            vec![(AUTHORIZATION.to_string(), format!("Bearer {t}"))]
        });
        let mut files = Vec::new();
        for e in entries.into_iter().filter(|e| e.kind == "file") {
            if !is_plain_path(&e.path) {
                return Err(SourceError::Failed(format!(
                    "the repository has a file name NDM will not write: {:?}",
                    e.path
                )));
            }
            let prefix = (kind != RepoKind::Model).then(|| kind.api());
            let segments = prefix
                .into_iter()
                .chain(repo.split('/'))
                .chain(["resolve", info.sha.as_str()])
                .chain(e.path.split('/'));
            let url = join(base, segments);
            files.push(RemoteFile {
                url,
                size: Some(e.size),
                git_id: (e.lfs.is_none() && is_git_id(&e.oid)).then_some(e.oid),
                sha256: e.lfs.map(|l| l.oid.to_ascii_lowercase()),
                headers: headers.clone(),
                // One file asked for by name goes straight into the folder.
                path: if e.path == path {
                    path.rsplit('/').next().unwrap_or(path).to_string()
                } else {
                    e.path
                },
            });
        }
        if files.is_empty() {
            return Err(SourceError::NotFound(if path.is_empty() {
                format!("{repo} has no files")
            } else {
                format!("{repo} has no file or folder {path}")
            }));
        }
        Ok(Listing {
            revision: info.sha,
            files,
        })
    }

    /// Append a folder's entries; false when it is not there.
    async fn tree(
        &self,
        mut url: Url,
        recursive: bool,
        token: Option<&str>,
        out: &mut Vec<Entry>,
    ) -> Result<bool, SourceError> {
        if recursive {
            url.query_pairs_mut().append_pair("recursive", "true");
        }
        loop {
            let origin = url.origin();
            let (body, headers) = match self.get(url, token).await? {
                Answer::Ok { body, headers } => (body, headers),
                Answer::Refused => return Ok(false),
            };
            out.extend(parse::<Vec<Entry>>(&body)?);
            if out.iter().filter(|e| e.kind == "file").count() > MAX_FILES
                || out.len() > 4 * MAX_FILES
            {
                return Err(SourceError::TooMany);
            }
            match next_page(&headers) {
                // The token goes along, so never to another site.
                Some(next) if next.origin() == origin => url = next,
                Some(_) => {
                    return Err(SourceError::Failed(
                        "the listing continues on another site".into(),
                    ));
                }
                None => return Ok(true),
            }
        }
    }
}

fn is_git_id(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The `rel="next"` address of a `Link` header.
fn next_page(h: &HeaderMap) -> Option<Url> {
    h.get(LINK)?.to_str().ok()?.split(',').find_map(|l| {
        let (url, params) = l.split_once('>')?;
        params
            .contains("rel=\"next\"")
            .then(|| Url::parse(url.trim().strip_prefix('<')?).ok())?
    })
}
