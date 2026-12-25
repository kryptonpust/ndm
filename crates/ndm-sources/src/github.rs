//! GitHub releases: the assets of the latest release, or of a tag.

use reqwest::header::{ACCEPT, AUTHORIZATION};
use serde::Deserialize;
use url::Url;

use crate::{Answer, Listing, RemoteFile, Resolver, SourceError, is_plain_name, join, parse};

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    #[serde(default)]
    state: String,
    /// `sha256:<hex>`; absent on older uploads.
    digest: Option<String>,
    /// The API's address of the asset (works with a token).
    url: Url,
    browser_download_url: Url,
}

#[derive(Deserialize)]
struct Repo {
    #[serde(default)]
    private: bool,
}

impl Resolver {
    pub(crate) async fn github(
        &self,
        repo: &str,
        tag: Option<&str>,
        asset: Option<&str>,
    ) -> Result<Listing, SourceError> {
        // Always with the token if there is one: anonymous use is limited to 60 an hour.
        let token = self.cfg.github_token.as_deref();
        let api = join(
            &self.cfg.github_api,
            std::iter::once("repos").chain(repo.split('/')),
        );
        let url = match tag {
            Some(t) => join(&api, ["releases", "tags", t]),
            None => join(&api, ["releases", "latest"]),
        };
        let Answer::Ok { body, .. } = self.get(url, token).await? else {
            let what = tag.map_or_else(
                || "a published release".into(),
                |t| format!("a release {t}"),
            );
            return Err(SourceError::NotFound(format!(
                "GitHub has no public repository {repo} with {what}; if it is private, set GITHUB_TOKEN"
            )));
        };
        let release: Release = parse(&body)?;
        // The token goes with the downloads only when the repository needs it.
        let private = match token {
            Some(t) => match self.get(api, Some(t)).await? {
                Answer::Ok { body, .. } => parse::<Repo>(&body)?.private,
                Answer::Refused => false,
            },
            None => false,
        };
        let headers = match token.filter(|_| private) {
            Some(t) => vec![
                (AUTHORIZATION.to_string(), format!("Bearer {t}")),
                (ACCEPT.to_string(), "application/octet-stream".to_string()),
            ],
            None => Vec::new(),
        };
        let files: Vec<RemoteFile> = release
            .assets
            .into_iter()
            .filter(|a| a.state.is_empty() || a.state == "uploaded")
            .filter(|a| is_plain_name(&a.name))
            .filter(|a| asset.is_none_or(|p| crate::glob_matches(p, &a.name)))
            .map(|a| RemoteFile {
                url: if private {
                    a.url
                } else {
                    a.browser_download_url
                },
                path: a.name,
                size: Some(a.size),
                sha256: a
                    .digest
                    .as_deref()
                    .and_then(|d| d.strip_prefix("sha256:"))
                    .map(str::to_ascii_lowercase),
                git_id: None,
                headers: headers.clone(),
            })
            .collect();
        if files.is_empty() {
            return Err(SourceError::NotFound(match asset {
                Some(p) => format!(
                    "release {} of {repo} has no asset matching {p}",
                    release.tag_name
                ),
                None => format!("release {} of {repo} has no files", release.tag_name),
            }));
        }
        Ok(Listing {
            revision: release.tag_name,
            files,
        })
    }
}
