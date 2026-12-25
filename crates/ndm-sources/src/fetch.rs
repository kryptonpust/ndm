//! Fetching one small file, such as the `.torrent` a page links to.

use std::time::Duration;

use reqwest::header::{LOCATION, USER_AGENT};
use reqwest::{Client, redirect};
use url::Url;

use crate::SourceError;

/// Most redirects followed.
const MAX_HOPS: usize = 10;

/// The bytes at `url`, at most `limit` of them. `headers` may carry a login: all of them
/// go to the origin of `url`, only the harmless ones (and of a `Referer` only what
/// [`ndm_types::referer_for`] leaves) to where it redirects elsewhere.
pub async fn fetch(
    url: &Url,
    user_agent: &str,
    headers: &[(String, String)],
    limit: usize,
) -> Result<Vec<u8>, SourceError> {
    let site = url.host_str().unwrap_or("the site").to_owned();
    let failed = |e: reqwest::Error| {
        SourceError::Failed(format!("the request to {site} failed: {}", e.without_url()))
    };
    // Redirects are followed here: reqwest's own would take most headers along.
    let client = Client::builder()
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(failed)?;
    let mut at = url.clone();
    let mut hops = 0;
    let mut resp = loop {
        let own = at.origin() == url.origin();
        let mut req = client.get(at.clone()).header(USER_AGENT, user_agent);
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("user-agent") || (!own && ndm_types::is_secret_header(k)) {
                continue;
            }
            req = match k.eq_ignore_ascii_case("referer") {
                false => req.header(k, v),
                true => match ndm_types::referer_for(v, &at) {
                    Some(v) => req.header(k, v),
                    None => req,
                },
            };
        }
        let resp = req.send().await.map_err(failed)?;
        let next = resp
            .headers()
            .get(LOCATION)
            .filter(|_| resp.status().is_redirection())
            .and_then(|to| at.join(&String::from_utf8_lossy(to.as_bytes())).ok());
        let Some(mut next) = next else {
            break resp;
        };
        if hops == MAX_HOPS || !matches!(next.scheme(), "http" | "https") {
            return Err(SourceError::Failed(format!("{site} redirects nowhere")));
        }
        hops += 1;
        let _ = next.set_username("");
        let _ = next.set_password(None);
        at = next;
    };
    if !resp.status().is_success() {
        return Err(SourceError::Failed(format!(
            "{site} answered HTTP {}",
            resp.status().as_u16()
        )));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(failed)? {
        if body.len() + chunk.len() > limit {
            return Err(SourceError::Failed(format!("{site} sent too large a file")));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::Redirect;
    use axum::{Router, routing::get};

    async fn serve(r: Router) -> Url {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let at = l.local_addr().expect("address");
        tokio::spawn(async move { axum::serve(l, r).await });
        Url::parse(&format!("http://{at}/")).expect("url")
    }

    fn cookie(h: &HeaderMap) -> String {
        let value = |n| h.get(n).and_then(|v| v.to_str().ok()).unwrap_or("none");
        match h.contains_key("cookie") {
            true => value("cookie").to_owned(),
            false => format!("{} {}", value("cookie"), value("private-token")),
        }
    }

    #[tokio::test]
    async fn a_login_stays_with_its_site() {
        let other =
            serve(Router::new().route("/f", get(|h: HeaderMap| async move { cookie(&h) }))).await;
        let to = other.join("f").expect("url").to_string();
        let site = serve(
            Router::new()
                .route("/f", get(|h: HeaderMap| async move { cookie(&h) }))
                .route(
                    "/away",
                    get(move || async move { Redirect::temporary(&to) }),
                )
                .route("/no", get(|| async { StatusCode::FORBIDDEN })),
        )
        .await;
        let login = [("Cookie".to_owned(), "id=1".to_owned())];
        let named = [("PRIVATE-TOKEN".to_owned(), "t".to_owned())];
        let away = site.join("away").expect("url");
        let got = fetch(&away, "x", &named, 100).await.expect("other site");
        assert_eq!(got, b"none none");
        let get = async |path: &str, limit| {
            fetch(&site.join(path).expect("url"), "x", &login, limit).await
        };
        assert_eq!(get("f", 100).await.expect("own site"), b"id=1");
        assert_eq!(get("away", 100).await.expect("other site"), b"none none");
        assert!(get("f", 2).await.is_err(), "too large");
        assert!(get("no", 100).await.is_err(), "refused");
    }
}
