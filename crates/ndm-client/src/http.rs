//! One-shot HTTP/1.1 requests over the local transport.

use std::path::Path;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response, header};
use hyper_util::rt::TokioIo;
use ndm_proto::ApiError;
use ndm_proto::VersionInfo;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{Client, ClientError};

/// Open a connection and send one request. The connection task ends when the
/// response body is dropped.
pub(crate) async fn send(
    endpoint: &Path,
    req: Request<Full<Bytes>>,
) -> Result<Response<Incoming>, ClientError> {
    let io = ndm_proto::transport::connect(endpoint).await?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
        .await
        .map_err(|e| ClientError::Protocol(e.to_string()))?;
    tokio::spawn(async move {
        // Errors surface on the response; nothing to report here.
        let _ = conn.await;
    });
    sender
        .send_request(req)
        .await
        .map_err(|e| ClientError::Io(std::io::Error::other(e)))
}

pub(crate) fn request(
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Bytes>,
) -> Result<Request<Full<Bytes>>, ClientError> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "ndm.local")
        .header(header::ACCEPT, "application/json");
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let has_body = body.is_some();
    if has_body {
        b = b.header(header::CONTENT_TYPE, "application/json");
    }
    b.body(Full::new(body.unwrap_or_default()))
        .map_err(|e| ClientError::Protocol(e.to_string()))
}

/// Turn a non-2xx answer into [`ClientError::Api`].
pub(crate) async fn error_from(resp: Response<Incoming>) -> ClientError {
    let status = resp.status().as_u16();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .map(http_body_util::Collected::to_bytes)
        .unwrap_or_default();
    match serde_json::from_slice::<ApiError>(&bytes) {
        Ok(e) => ClientError::Api {
            status,
            code: Some(e.error.code),
            message: e.error.message,
        },
        Err(_) => ClientError::Api {
            status,
            code: None,
            message: format!("HTTP {status}: {}", String::from_utf8_lossy(&bytes)),
        },
    }
}

async fn run(
    client: &Client,
    method: &str,
    path: &str,
    body: Option<Bytes>,
) -> Result<Bytes, ClientError> {
    let req = request(method, path, Some(client.token()), body)?;
    let resp = send(client.endpoint(), req).await?;
    if !resp.status().is_success() {
        return Err(error_from(resp).await);
    }
    resp.into_body()
        .collect()
        .await
        .map(http_body_util::Collected::to_bytes)
        .map_err(|e| ClientError::Io(std::io::Error::other(e)))
}

/// A JSON call with a JSON answer.
pub(crate) async fn call<T: DeserializeOwned, B: Serialize>(
    client: &Client,
    method: &str,
    path: &str,
    body: Option<&B>,
) -> Result<T, ClientError> {
    let body = body
        .map(|b| serde_json::to_vec(b).map(Bytes::from))
        .transpose()
        .map_err(|e| ClientError::Protocol(e.to_string()))?;
    let bytes = run(client, method, path, body).await?;
    serde_json::from_slice(&bytes).map_err(|e| ClientError::Protocol(e.to_string()))
}

/// A call whose answer has no body.
pub(crate) async fn call_empty(
    client: &Client,
    method: &str,
    path: &str,
) -> Result<(), ClientError> {
    run(client, method, path, None).await.map(drop)
}

/// A JSON call whose answer has no body.
pub(crate) async fn send_only<B: Serialize>(
    client: &Client,
    method: &str,
    path: &str,
    body: &B,
) -> Result<(), ClientError> {
    let body = serde_json::to_vec(body).map_err(|e| ClientError::Protocol(e.to_string()))?;
    run(client, method, path, Some(body.into())).await.map(drop)
}

/// `GET /version` (no token needed).
pub(crate) async fn fetch_version(endpoint: &Path) -> Result<VersionInfo, ClientError> {
    let resp = send(endpoint, request("GET", "/version", None, None)?).await?;
    if !resp.status().is_success() {
        return Err(error_from(resp).await);
    }
    let bytes = resp
        .into_body()
        .collect()
        .await
        .map_err(|e| ClientError::Io(std::io::Error::other(e)))?
        .to_bytes();
    serde_json::from_slice(&bytes).map_err(|e| ClientError::Protocol(e.to_string()))
}
