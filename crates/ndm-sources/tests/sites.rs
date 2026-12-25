//! Listing against a made-up Hugging Face and GitHub.
#![allow(missing_docs, clippy::unwrap_used)]

use axum::Router;
use axum::extract::{Path, Query};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ndm_sources::{Config, Listing, Resolver, SourceError, Spec};
use serde_json::json;
use url::Url;

const SHA: &str = "71034c5d8bde858ff824298bdedc65515b97d2b9";

fn authorised(h: &HeaderMap) -> bool {
    h.get("authorization").is_some_and(|v| v == "Bearer good")
}

async fn revision(Path((_, name, rev)): Path<(String, String, String)>, h: HeaderMap) -> Response {
    let gated = match name.as_str() {
        "gated" => json!("manual"),
        "private" if !authorised(&h) => return StatusCode::UNAUTHORIZED.into_response(),
        "missing" => return StatusCode::UNAUTHORIZED.into_response(),
        _ => json!(false),
    };
    if rev != "main" && rev != "refs/pr/1" {
        return StatusCode::NOT_FOUND.into_response();
    }
    axum::Json(json!({"sha": SHA, "private": name == "private", "gated": gated})).into_response()
}

async fn tree(
    Path((org, name, path)): Path<(String, String, String)>,
    Query(q): Query<std::collections::HashMap<String, String>>,
    h: HeaderMap,
) -> Response {
    let host = h["host"].to_str().unwrap();
    let file = |p: &str| json!({"type": "file", "path": p, "size": 5, "oid": "e".repeat(40)});
    if name == "evil" {
        return axum::Json(json!([file("../../.bashrc")])).into_response();
    }
    if name == "elsewhere" {
        let next = "<https://other.example/api>; rel=\"next\"";
        return ([("link", next)], axum::Json(json!([file("a")]))).into_response();
    }
    let sub = path.strip_prefix(SHA).unwrap().trim_start_matches('/');
    match (sub, q.contains_key("cursor")) {
        ("", false) => {
            let link = format!(
                "<http://{host}/api/models/{org}/{name}/tree/{SHA}?recursive=true&cursor=2>; rel=\"next\""
            );
            let big = json!({"type": "file", "path": "model.bin", "size": 9, "oid": "f".repeat(40),
                "lfs": {"oid": "AB".repeat(32), "size": 9}});
            (
                [("link", link)],
                axum::Json(json!([file("config.json"), big])),
            )
                .into_response()
        }
        ("", true) => axum::Json(json!([
            {"type": "directory", "path": "sub", "size": 0},
            file("sub/a b.txt")
        ]))
        .into_response(),
        ("sub", _) => axum::Json(json!([file("sub/a b.txt")])).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn release(Path((_, name, which)): Path<(String, String, String)>, h: HeaderMap) -> Response {
    if name == "limited" {
        return (StatusCode::FORBIDDEN, [("x-ratelimit-remaining", "0")]).into_response();
    }
    if name == "private" && !authorised(&h) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let tag = match which.as_str() {
        "latest" => "v2",
        "tags/v1" => "v1",
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let asset = |n: &str, state: &str| {
        json!({"name": n, "size": 3, "state": state, "digest": format!("sha256:{}", "cd".repeat(32)),
            "url": "https://api.example/assets/1",
            "browser_download_url": format!("https://github.example/{tag}/{n}")})
    };
    axum::Json(json!({"tag_name": tag, "assets":
        [asset("tool-linux.tgz", "uploaded"), asset("tool-mac.zip", "uploaded"), asset("half", "starter")]}))
    .into_response()
}

async fn list(address: &str, token: Option<&str>) -> Result<Listing, SourceError> {
    let app = Router::new()
        .route("/api/models/{org}/{name}/revision/{rev}", get(revision))
        .route("/api/models/{org}/{name}/tree/{*path}", get(tree))
        .route("/repos/{owner}/{name}/releases/{*which}", get(release))
        .route(
            "/repos/{owner}/{name}",
            get(|Path((_, n)): Path<(String, String)>| async move {
                axum::Json(json!({"private": n == "private"}))
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}", l.local_addr().unwrap())).unwrap();
    tokio::spawn(async move { axum::serve(l, app).await });
    let cfg = Config {
        hf_endpoint: base.clone(),
        github_api: base,
        hf_token: token.map(str::to_owned),
        github_token: token.map(str::to_owned),
    };
    let spec = Spec::parse(address).expect("known scheme")?;
    Resolver::new(cfg)?.list(&spec).await
}

#[tokio::test]
async fn a_whole_repository_over_several_pages() {
    let l = list("hf://o/n", None).await.unwrap();
    assert_eq!(l.revision, SHA);
    let paths: Vec<_> = l.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["config.json", "model.bin", "sub/a b.txt"]);
    assert_eq!(l.files[0].sha256, None);
    assert_eq!(l.files[0].git_id.as_deref(), Some("e".repeat(40).as_str()));
    // For a large file the Git id is that of a pointer, not of the file.
    assert_eq!(l.files[1].git_id, None);
    assert_eq!(l.files[1].sha256.as_deref(), Some("ab".repeat(32).as_str()));
    assert!(
        l.files[2]
            .url
            .path()
            .ends_with(&format!("/o/n/resolve/{SHA}/sub/a%20b.txt")),
        "{}",
        l.files[2].url
    );
    assert!(l.files.iter().all(|f| f.headers.is_empty()));
}

#[tokio::test]
async fn one_file_a_folder_and_a_revision_with_a_slash() {
    let l = list("hf://o/n@refs%2Fpr%2F1/sub/a b.txt", None)
        .await
        .unwrap();
    assert_eq!(l.files.len(), 1);
    assert_eq!(l.files[0].path, "a b.txt", "no folder for a single file");
    assert_eq!(
        list("hf://o/n/sub", None).await.unwrap().files[0].path,
        "sub/a b.txt"
    );
    for missing in ["hf://o/n/nope.txt", "hf://o/n@v9", "hf://o/missing"] {
        assert!(
            matches!(list(missing, None).await, Err(SourceError::NotFound(_))),
            "{missing}"
        );
    }
}

#[tokio::test]
async fn the_token_goes_only_where_it_is_needed() {
    let secret = |l: &Listing| l.files.iter().all(|f| f.headers[0].1 == "Bearer good");
    assert!(
        list("hf://o/n", Some("good")).await.unwrap().files[0]
            .headers
            .is_empty()
    );
    assert!(secret(&list("hf://o/private", Some("good")).await.unwrap()));
    assert!(secret(&list("hf://o/gated", Some("good")).await.unwrap()));
    for a in ["hf://o/private", "hf://o/gated", "gh://o/private"] {
        let e = list(a, None).await.unwrap_err().to_string();
        assert!(e.contains("TOKEN"), "{e}");
    }
    assert!(
        list("gh://o/r", Some("good")).await.unwrap().files[0]
            .headers
            .is_empty()
    );
    let l = list("gh://o/private", Some("good")).await.unwrap();
    assert!(secret(&l));
    assert_eq!(l.files[0].url.host_str(), Some("api.example"));
}

#[tokio::test]
async fn hostile_listings_are_refused() {
    let e = list("hf://o/evil", None).await.unwrap_err().to_string();
    assert!(e.contains("will not write"), "{e}");
    let e = list("hf://o/elsewhere", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("another site"), "{e}");
}

#[tokio::test]
async fn github_releases() {
    let l = list("gh://o/r", None).await.unwrap();
    assert_eq!(
        (l.revision.as_str(), l.files.len()),
        ("v2", 2),
        "no half-uploaded asset"
    );
    assert_eq!(l.files[0].sha256.as_deref(), Some("cd".repeat(32).as_str()));
    let l = list("gh://o/r@v1/*linux*", None).await.unwrap();
    assert_eq!(l.files.len(), 1);
    assert_eq!(
        l.files[0].url.as_str(),
        "https://github.example/v1/tool-linux.tgz"
    );
    assert!(matches!(
        list("gh://o/r/*.deb", None).await,
        Err(SourceError::NotFound(_))
    ));
    assert!(matches!(
        list("gh://o/limited", None).await,
        Err(SourceError::RateLimited(_))
    ));
}
