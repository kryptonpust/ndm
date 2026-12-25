//! A local HTTP server whose clients are on lines of different speed. A client names
//! its line in the header `x-line`, or with its `User-Agent`.
#![allow(dead_code, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Response, StatusCode, header};
use axum::routing::any;
use bytes::Bytes;
use ndm_swarm::Throttle;
use url::Url;

pub struct Server {
    pub data: Bytes,
    pub etag: Mutex<String>,
    /// Lines by name. Others have no limit.
    pub lines: BTreeMap<String, Throttle>,
    /// Lines that get 403.
    pub refused: BTreeSet<String>,
    /// Time from request to answer.
    pub delay: Duration,
    /// Ignore `Range`.
    pub no_ranges: bool,
    pub sent: AtomicU64,
    pub by_line: Mutex<BTreeMap<String, u64>>,
    /// Most bytes per second for one connection; 0: any.
    pub each: u64,
}

impl Server {
    pub fn new(data: Bytes) -> Self {
        Self {
            data,
            etag: Mutex::new("\"v1\"".into()),
            lines: BTreeMap::new(),
            refused: BTreeSet::new(),
            delay: Duration::ZERO,
            no_ranges: false,
            sent: AtomicU64::new(0),
            by_line: Mutex::default(),
            each: 0,
        }
    }

    /// Serve until the runtime ends.
    pub async fn start(self) -> (Arc<Self>, Url) {
        let this = Arc::new(self);
        let app = Router::new()
            .route("/file.bin", any(answer))
            .with_state(this.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move { axum::serve(listener, app).await });
        let url = format!("http://{addr}/file.bin").parse().expect("url");
        (this, url)
    }
}

async fn answer(State(s): State<Arc<Server>>, method: Method, h: HeaderMap) -> Response<Body> {
    tokio::time::sleep(s.delay).await;
    let get = |n: &str| h.get(n).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let line = get("x-line").or_else(|| get("user-agent"));
    let line = line.unwrap_or_default();
    let empty = |status| {
        Response::builder()
            .status(status)
            .body(Body::empty())
            .expect("response")
    };
    if s.refused.contains(&line) {
        return empty(StatusCode::FORBIDDEN);
    }
    let etag = s.etag.lock().expect("etag").clone();
    let total = s.data.len();
    let range = get("range")
        .filter(|_| !s.no_ranges && get("if-range").is_none_or(|v| v == etag))
        .and_then(|r| {
            let (a, b) = r.strip_prefix("bytes=")?.split_once('-')?;
            Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()? + 1))
        });
    let (from, to) = range.unwrap_or((0, total));
    let mut resp = Response::builder();
    if !etag.is_empty() {
        resp = resp.header(header::ETAG, etag);
    }
    resp = resp.header(header::CONTENT_LENGTH, to - from);
    if range.is_some() {
        resp = resp.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {from}-{}/{total}", to - 1),
        );
    }
    if method == Method::HEAD {
        return resp.body(Body::empty()).expect("response");
    }
    let throttle = s
        .lines
        .get(&line)
        .cloned()
        .unwrap_or_else(Throttle::unlimited);
    let own = Throttle::new(s.each);
    let body = futures::stream::unfold(from, move |at| {
        let (s, throttle, own) = (s.clone(), throttle.clone(), own.clone());
        let line = line.clone();
        async move {
            if at >= to {
                return None;
            }
            let end = to.min(at + 64 * 1024);
            own.take(end - at).await;
            throttle.take(end - at).await;
            *s.by_line.lock().expect("lines").entry(line).or_default() += (end - at) as u64;
            s.sent.fetch_add((end - at) as u64, Ordering::Relaxed);
            Some((Ok::<_, std::io::Error>(s.data.slice(at..end)), end))
        }
    });
    resp.body(Body::from_stream(body)).expect("response")
}
