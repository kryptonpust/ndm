//! In-process fixture HTTP server with switchable misbehaviour, plus helpers.
#![allow(dead_code, missing_docs)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, Method, Response, StatusCode, header};
use axum::routing::any;
use bytes::Bytes;
use ndm_engine::{Engine, EngineConfig, JobOutcome, Progress};
use ndm_store::Store;
use ndm_types::{JobId, JobRequest};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Deterministic, non-repeating-ish test data so shifted or spliced bytes are detected.
pub fn pattern(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (0..len)
        .map(|_| {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (x >> 33) as u8
        })
        .collect()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

#[derive(Clone)]
pub struct Behavior {
    pub ignore_range: bool,
    pub ignore_if_range: bool,
    pub wrong_start: bool,
    pub no_length: bool,
    /// Switch to version 2 (new ETag, new bytes) when this many GETs have been seen.
    pub swap_after_gets: Option<usize>,
    /// Cut the next N large GET bodies in half (connection error mid-body).
    pub truncate_bodies: usize,
    /// Stall the next N large GET bodies forever after half of the bytes (slow-loris).
    pub stall_bodies: usize,
    /// Accept the next N GETs but never send response headers.
    pub stall_headers: usize,
    /// Respond to the next GETs with these statuses (and optional `Retry-After`).
    pub fail_gets: Vec<(u16, Option<&'static str>)>,
    pub always_status: Option<u16>,
    /// Answer 503 to every GET after the first N (the resolve probe is GET #1).
    pub fail_after_gets: Option<usize>,
    /// Abort every in-flight body at its next chunk (simulates an outage).
    pub kill_streams: bool,
    pub chunk: usize,
    pub chunk_delay: Duration,
    /// Extra per-chunk delay for ranges that start at byte 0.
    pub slow_start_delay: Duration,
    pub content_disposition: Option<String>,
    /// Claim this total size in `HEAD` and `Content-Range` (bytes are still the real ones).
    pub advertise_len: Option<u64>,
}

impl Default for Behavior {
    fn default() -> Self {
        Self {
            ignore_range: false,
            ignore_if_range: false,
            wrong_start: false,
            no_length: false,
            swap_after_gets: None,
            truncate_bodies: 0,
            stall_bodies: 0,
            stall_headers: 0,
            fail_gets: Vec::new(),
            always_status: None,
            fail_after_gets: None,
            kill_streams: false,
            chunk: 16 * 1024,
            chunk_delay: Duration::ZERO,
            slow_start_delay: Duration::ZERO,
            content_disposition: None,
            advertise_len: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub method: String,
    pub path: String,
    pub range: Option<String>,
    pub if_range: Option<String>,
    pub host: Option<String>,
    pub cookie: Option<String>,
    pub headers: HeaderMap,
}

impl LogEntry {
    /// Start offset of the Range header, if any.
    pub fn range_start(&self) -> Option<u64> {
        let r = self.range.as_ref()?.strip_prefix("bytes=")?;
        r.split('-').next()?.parse().ok()
    }
}

pub struct Fixture {
    pub addr: SocketAddr,
    pub versions: Vec<Arc<Vec<u8>>>,
    behavior: Mutex<Behavior>,
    current: AtomicUsize,
    gets: AtomicUsize,
    pub served: AtomicU64,
    log: Mutex<Vec<LogEntry>>,
}

impl Fixture {
    /// Start a server holding one version (or two, for ETag-change tests).
    pub async fn start(versions: Vec<Vec<u8>>, behavior: Behavior) -> Arc<Fixture> {
        Self::start_with_routes(versions, behavior, Router::new()).await
    }

    /// Like [`Fixture::start`], with more routes on the same server (a site that also
    /// serves a manifest or checksum files next to the file).
    pub async fn start_with_routes(
        versions: Vec<Vec<u8>>,
        behavior: Behavior,
        extra: Router,
    ) -> Arc<Fixture> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let fx = Arc::new(Fixture {
            addr,
            versions: versions.into_iter().map(Arc::new).collect(),
            behavior: Mutex::new(behavior),
            current: AtomicUsize::new(0),
            gets: AtomicUsize::new(0),
            served: AtomicU64::new(0),
            log: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .route("/file", any(file))
            .route(
                "/redir1",
                any(|| async { redirect("/file", StatusCode::FOUND) }),
            )
            .route(
                "/redir2",
                any(|| async { redirect("/redir1", StatusCode::MOVED_PERMANENTLY) }),
            )
            .route("/missing", any(|| async { StatusCode::NOT_FOUND }))
            .with_state(Arc::clone(&fx))
            .merge(extra);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        fx
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    pub fn log(&self) -> Vec<LogEntry> {
        self.log.lock().expect("log").clone()
    }

    pub fn get_requests(&self) -> Vec<LogEntry> {
        self.log()
            .into_iter()
            .filter(|e| e.method == "GET")
            .collect()
    }

    pub fn set(&self, f: impl FnOnce(&mut Behavior)) {
        f(&mut self.behavior.lock().expect("behavior"));
    }

    /// Serve version `v` from now on (the source "changes").
    pub fn set_version(&self, v: usize) {
        self.current.store(v, Ordering::SeqCst);
    }

    pub fn head_requests(&self) -> usize {
        self.log().iter().filter(|e| e.method == "HEAD").count()
    }

    pub fn bytes_served(&self) -> u64 {
        self.served.load(Ordering::Relaxed)
    }
}

fn redirect(to: &str, status: StatusCode) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::LOCATION, to)
        .body(Body::empty())
        .expect("response")
}

fn parse_range(v: &str, len: u64) -> Option<(u64, u64)> {
    let spec = v.strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    let a: u64 = a.parse().ok()?;
    let b: u64 = if b.is_empty() {
        len - 1
    } else {
        b.parse().ok()?
    };
    Some((a, b.min(len - 1)))
}

async fn file(
    State(fx): State<Arc<Fixture>>,
    RawQuery(query): RawQuery,
    method: Method,
    headers: HeaderMap,
) -> Response<Body> {
    let is_head = method == Method::HEAD;
    let hv = |n: header::HeaderName| {
        headers
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    fx.log.lock().expect("log").push(LogEntry {
        method: method.to_string(),
        path: query.map_or_else(|| "/file".to_string(), |q| format!("/file?{q}")),
        range: hv(header::RANGE),
        if_range: hv(header::IF_RANGE),
        host: hv(header::HOST),
        cookie: hv(header::COOKIE),
        headers: headers.clone(),
    });
    let b = fx.behavior.lock().expect("behavior").clone();
    if !is_head {
        let n = fx.gets.fetch_add(1, Ordering::SeqCst) + 1;
        if b.swap_after_gets.is_some_and(|k| n >= k) && fx.versions.len() > 1 {
            fx.current.store(1, Ordering::SeqCst);
        }
        let failure = {
            let mut g = fx.behavior.lock().expect("behavior");
            if g.fail_gets.is_empty() {
                None
            } else {
                Some(g.fail_gets.remove(0))
            }
        };
        let failure = failure
            .or(b.always_status.map(|c| (c, None)))
            .or(b.fail_after_gets.filter(|&k| n > k).map(|_| (503, None)));
        if let Some((code, retry_after)) = failure {
            let mut r = Response::builder().status(code);
            if let Some(ra) = retry_after {
                r = r.header(header::RETRY_AFTER, ra);
            }
            return r.body(Body::empty()).expect("response");
        }
    }

    if !is_head {
        let stall = {
            let mut g = fx.behavior.lock().expect("behavior");
            let stall = g.stall_headers > 0;
            g.stall_headers = g.stall_headers.saturating_sub(1);
            stall
        };
        if stall {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    }

    let ver = fx.current.load(Ordering::SeqCst);
    let data = Arc::clone(&fx.versions[ver]);
    let len = data.len() as u64;
    let etag = format!("\"v{ver}\"");
    let lm = format!("Wed, 21 Oct 2015 07:28:0{ver} GMT");

    let ranged = !(b.ignore_range || b.no_length);
    let range = if ranged && len > 0 {
        hv(header::RANGE).and_then(|v| parse_range(&v, len))
    } else {
        None
    };
    let if_range_ok =
        hv(header::IF_RANGE).is_none_or(|v| b.ignore_if_range || v == etag || v == lm);

    let mut resp = Response::builder()
        .header(header::ETAG, &etag)
        .header(header::LAST_MODIFIED, &lm);
    if ranged {
        resp = resp.header(header::ACCEPT_RANGES, "bytes");
    }
    if let Some(cd) = &b.content_disposition {
        resp = resp.header(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(cd).expect("cd"),
        );
    }

    let (status, from, to) = match range {
        Some((a, e)) if if_range_ok && a < len => {
            let adv_start = if b.wrong_start && a > 0 { a + 1 } else { a };
            resp = resp.header(
                header::CONTENT_RANGE,
                format!("bytes {adv_start}-{e}/{}", b.advertise_len.unwrap_or(len)),
            );
            (StatusCode::PARTIAL_CONTENT, a, e + 1)
        }
        _ => (StatusCode::OK, 0, len),
    };
    if !b.no_length {
        let clen = match b.advertise_len {
            Some(adv) if is_head => adv,
            _ => to - from,
        };
        resp = resp.header(header::CONTENT_LENGTH, clen);
    }
    let resp = resp.status(status);
    if is_head {
        return resp.body(Body::empty()).expect("response");
    }

    let mut cut = None;
    let mut stall = false;
    if to - from >= 4096 {
        let mut g = fx.behavior.lock().expect("behavior");
        if g.truncate_bodies > 0 {
            g.truncate_bodies -= 1;
            cut = Some(((to - from) / 2) as usize);
        } else if g.stall_bodies > 0 {
            g.stall_bodies -= 1;
            cut = Some(((to - from) / 2) as usize);
            stall = true;
        }
    }
    let delay = b.chunk_delay
        + if from == 0 {
            b.slow_start_delay
        } else {
            Duration::ZERO
        };
    resp.body(body(
        Arc::clone(&data),
        from as usize,
        to as usize,
        b.chunk,
        delay,
        cut,
        stall,
        Arc::clone(&fx),
    ))
    .expect("response")
}

#[allow(clippy::too_many_arguments)]
fn body(
    data: Arc<Vec<u8>>,
    from: usize,
    to: usize,
    chunk: usize,
    delay: Duration,
    cut: Option<usize>,
    stall: bool,
    fx: Arc<Fixture>,
) -> Body {
    struct St {
        pos: usize,
        sent: usize,
        failed: bool,
    }
    let stream = futures::stream::unfold(
        St {
            pos: from,
            sent: 0,
            failed: false,
        },
        move |mut s| {
            let data = Arc::clone(&data);
            let fx = Arc::clone(&fx);
            async move {
                if s.failed || s.pos >= to {
                    return None;
                }
                if fx.behavior.lock().expect("behavior").kill_streams {
                    s.failed = true;
                    return Some((Err(std::io::Error::other("fixture outage")), s));
                }
                if let Some(c) = cut
                    && s.sent >= c
                {
                    if stall {
                        // Keep the connection open and say nothing, forever.
                        futures::future::pending::<()>().await;
                    }
                    // Without a pause hyper drops the half it has not sent yet.
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    s.failed = true;
                    return Some((Err(std::io::Error::other("fixture cut the body")), s));
                }
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let mut end = (s.pos + chunk).min(to);
                if let Some(c) = cut {
                    end = end.min(s.pos + (c - s.sent));
                }
                let bytes = Bytes::copy_from_slice(&data[s.pos..end]);
                fx.served.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                s.sent += end - s.pos;
                s.pos = end;
                Some((Ok::<_, std::io::Error>(bytes), s))
            }
        },
    );
    Body::from_stream(stream)
}

// ---------------------------------------------------------------------------
// Engine helpers
// ---------------------------------------------------------------------------

/// Fast timings for tests.
pub fn test_config() -> EngineConfig {
    EngineConfig {
        min_split_size: 64 * 1024,
        checkpoint_interval: Duration::from_millis(30),
        backoff_min: Duration::from_millis(5),
        backoff_max: Duration::from_millis(50),
        hasher_poll: Duration::from_millis(2),
        no_proxy: true,
        read_timeout: Duration::from_secs(10),
        ..EngineConfig::default()
    }
}

pub fn request(url: &str, dir: &std::path::Path, connections: u32) -> JobRequest {
    let mut r = JobRequest::http_to_dir(url, dir).expect("request");
    r.policy.connections = connections;
    // Most tests compare digests; `hashing.rs` covers the default (off).
    r.policy.hash = Some(true);
    r
}

pub struct Harness {
    pub engine: Engine,
    pub store: Store,
    pub dir: tempfile::TempDir,
}

impl Harness {
    pub fn new(cfg: EngineConfig) -> Self {
        let dir = tempfile::tempdir().expect("tmp");
        let store = Store::open(&dir.path().join("ndm.db")).expect("store");
        let engine = Engine::new(cfg, store.clone()).expect("engine");
        Self { engine, store, dir }
    }

    /// A harness whose engine has a cache under `<tmp>/cache`.
    pub fn with_cache(mut cfg: EngineConfig, mode: ndm_engine::CacheMode) -> Self {
        let dir = tempfile::tempdir().expect("tmp");
        cfg.cache = Some(ndm_engine::CacheConfig {
            dir: dir.path().join("cache"),
            mode,
            max_bytes: None,
        });
        let store = Store::open(&dir.path().join("ndm.db")).expect("store");
        let engine = Engine::new(cfg, store.clone()).expect("engine");
        Self { engine, store, dir }
    }

    pub fn out_n(&self, n: u32) -> std::path::PathBuf {
        self.dir.path().join(format!("out{n}"))
    }

    pub fn out(&self) -> std::path::PathBuf {
        self.dir.path().join("out")
    }

    pub async fn download(&self, req: &JobRequest) -> JobOutcome {
        let job = self.engine.submit(req, false).expect("submit");
        self.run(job.id).await
    }

    pub async fn run(&self, id: JobId) -> JobOutcome {
        let (tx, _rx) = watch::channel(Progress::default());
        tokio::time::timeout(
            Duration::from_secs(60),
            self.engine.run_job(id, CancellationToken::new(), tx),
        )
        .await
        .expect("job timed out")
        .expect("engine error")
    }
}
