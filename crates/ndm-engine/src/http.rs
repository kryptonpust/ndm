//! HTTP source driver: client construction, resolve (HEAD, then a range
//! probe), and strictly validated ranged / plain GETs.
//!
//! Rules enforced here (architecture §4.3, §10):
//! - a ranged request is only accepted as `206` whose `Content-Range` starts
//!   exactly at the requested offset;
//! - a `200` to a ranged request is never written at an offset;
//! - changed validators (ETag, Last-Modified) or size mean *restart*, never splice;
//! - no compression (`Accept-Encoding: identity`), so byte offsets are file offsets;
//! - redirects are followed (max 10) but https -> http is refused;
//! - secret headers (all but a few harmless ones) go only to the origin of the
//!   job's own URL, and another origin learns only the origin of the `Referer`.
//!   That is why redirects are followed here and not by reqwest, which forwards
//!   all but a few fixed header names (`X-Api-Key` is not one of them);
//! - a public address does not redirect into this machine or its networks.
//!
//! Cookies: a job with cookies gets its own client and jar (see `Engine::client_for`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use ndm_types::ErrorClass;
use reqwest::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_LENGTH,
    CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderMap, HeaderName, HeaderValue, IF_RANGE, LAST_MODIFIED,
    LOCATION, RANGE, REFERER, RETRY_AFTER,
};
use reqwest::{Client, Method, Response, StatusCode, redirect};
use url::{Host, Url};

use crate::config::EngineConfig;
use crate::error::{FetchError, RestartReason};
use crate::filename;

/// Build the shared HTTP client: rustls (aws-lc-rs provider, OS trust store
/// via rustls-platform-verifier), proxy from the environment. It does not follow
/// redirects; `HttpDriver` does.
pub(crate) fn build_client(cfg: &EngineConfig) -> Result<Client, reqwest::Error> {
    client_builder(cfg).build()
}

/// A client with its own cookie jar (one job's cookies; see `JobRequest::cookies`).
pub(crate) fn build_client_with_jar(
    cfg: &EngineConfig,
    jar: std::sync::Arc<reqwest::cookie::Jar>,
) -> Result<Client, reqwest::Error> {
    client_builder(cfg).cookie_provider(jar).build()
}

fn client_builder(cfg: &EngineConfig) -> reqwest::ClientBuilder {
    let mut b = Client::builder()
        .redirect(redirect::Policy::none())
        .connect_timeout(cfg.connect_timeout)
        .read_timeout(cfg.read_timeout)
        .user_agent(cfg.user_agent.clone());
    if cfg.no_proxy {
        b = b.no_proxy();
    }
    for (name, addr) in &cfg.debug_resolve {
        b = b.resolve(name, *addr);
    }
    b
}

/// Server validators of one representation of the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Validators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

impl Validators {
    pub(crate) fn from_headers(h: &HeaderMap) -> Self {
        let get = |n: &HeaderName| h.get(n).and_then(|v| v.to_str().ok()).map(str::to_owned);
        Self {
            etag: get(&ETAG),
            last_modified: get(&LAST_MODIFIED),
        }
    }

    /// Value for `If-Range`: a strong ETag, else `Last-Modified` (weak ETags are not allowed).
    pub(crate) fn if_range(&self) -> Option<String> {
        match &self.etag {
            Some(e) if !e.starts_with("W/") => Some(e.clone()),
            _ => self.last_modified.clone(),
        }
    }

    /// True if `other` positively identifies the same representation: at
    /// least one validator is present on both sides and equal, none differs.
    pub(crate) fn confirms(&self, other: &Validators) -> bool {
        !self.conflicts_with(other)
            && ((self.etag.is_some() && self.etag == other.etag)
                || (self.last_modified.is_some() && self.last_modified == other.last_modified))
    }

    /// True if `other` proves a different representation. Missing headers prove nothing.
    pub(crate) fn conflicts_with(&self, other: &Validators) -> bool {
        match (&self.etag, &other.etag) {
            (Some(a), Some(b)) if a != b => return true,
            _ => {}
        }
        matches!((&self.last_modified, &other.last_modified), (Some(a), Some(b)) if a != b)
    }
}

/// Outcome of resolving a URL.
#[derive(Debug, Clone)]
pub(crate) struct Probe {
    pub final_url: Url,
    pub size: Option<u64>,
    pub accepts_ranges: bool,
    pub validators: Validators,
    pub filename: String,
    pub content_type: Option<String>,
}

/// A parsed `Content-Range: bytes first-last/total` (total may be `*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContentRange {
    pub first: u64,
    pub last: u64,
    pub total: Option<u64>,
}

pub(crate) fn parse_content_range(v: &str) -> Option<ContentRange> {
    let rest = v.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let (first, last) = range.trim().split_once('-')?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    let (first, last) = (first.trim().parse().ok()?, last.trim().parse().ok()?);
    (first <= last).then_some(ContentRange { first, last, total })
}

/// `Content-Range: bytes */total` as sent with 416.
pub(crate) fn parse_unsatisfied(v: &str) -> Option<u64> {
    v.trim()
        .strip_prefix("bytes")?
        .trim_start()
        .strip_prefix("*/")?
        .trim()
        .parse()
        .ok()
}

/// `Retry-After` as delta-seconds or an HTTP date.
pub(crate) fn parse_retry_after(h: &HeaderMap, cap: Duration) -> Option<Duration> {
    let v = h.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let d = if let Ok(secs) = v.parse::<u64>() {
        Duration::from_secs(secs)
    } else {
        let when = httpdate::parse_http_date(v).ok()?;
        when.duration_since(std::time::SystemTime::now())
            .unwrap_or(Duration::ZERO)
    };
    Some(d.min(cap))
}

/// Most redirects followed for one request.
const MAX_REDIRECTS: usize = 10;

/// Per-job HTTP access: shared client plus the job's extra headers.
#[derive(Clone)]
pub(crate) struct HttpDriver {
    client: Client,
    /// All headers of the job, for `origin` only.
    headers: HeaderMap,
    /// `headers` without the secret ones, for every other origin.
    public_headers: HeaderMap,
    /// The URL the job was given: secret headers may go to its origin, and it tells
    /// whether redirects into this network are fine. `None`: secrets go nowhere.
    job_url: Option<Url>,
    retry_after_cap: Duration,
    /// Refuse addresses of this machine and its networks, at every hop.
    public_only: bool,
}

impl HttpDriver {
    /// A driver that sends no secret header anywhere until it is told the job's
    /// origin, see [`Self::with_origin`].
    pub(crate) fn new(
        client: Client,
        extra: &[(String, String)],
        retry_after_cap: Duration,
    ) -> Result<Self, FetchError> {
        let mut headers = HeaderMap::new();
        for (k, v) in extra {
            let name = HeaderName::from_bytes(k.as_bytes()).map_err(|e| {
                FetchError::fatal(
                    ErrorClass::Permanent,
                    format!("invalid header name {k:?}: {e}"),
                )
            })?;
            let value = HeaderValue::from_str(v).map_err(|_| {
                FetchError::fatal(
                    ErrorClass::Permanent,
                    format!("invalid value for header {k:?}"),
                )
            })?;
            headers.append(name, value);
        }
        headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        let public_headers = headers
            .iter()
            .filter(|(name, _)| !ndm_types::is_secret_header(name.as_str()))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        Ok(Self {
            client,
            headers,
            public_headers,
            job_url: None,
            retry_after_cap,
            public_only: false,
        })
    }

    /// For a video in pieces, whose playlists (from the network) name the addresses:
    /// when the job's own address is a public one, nothing is fetched from this
    /// machine or its networks.
    pub(crate) fn for_playlist(mut self, job_url: &Url) -> Self {
        self.public_only = !is_local(job_url);
        self
    }

    /// Allow secret headers to go to the origin (scheme, host, port) of
    /// `job_url`: the URL the job was given, never one a server redirected to.
    /// A `user:password@` in it counts as an `Authorization` header.
    pub(crate) fn with_origin(mut self, job_url: &Url) -> Self {
        self.job_url = Some(job_url.clone());
        if !self.headers.contains_key(AUTHORIZATION)
            && let Some(v) = basic_auth(job_url)
        {
            self.headers.insert(AUTHORIZATION, v);
        }
        self
    }

    /// Send a request and follow redirects, choosing the headers anew for each
    /// hop. `extra` (`Range`, `If-Range`) goes along on every hop.
    async fn send(
        &self,
        method: Method,
        url: &Url,
        extra: &HeaderMap,
    ) -> Result<Response, FetchError> {
        let mut url = url.clone();
        let mut hops = 0;
        loop {
            if self.public_only && is_local(&url) {
                return Err(FetchError::fatal(
                    ErrorClass::Permanent,
                    "refusing an address on this device or its network, named by a site",
                ));
            }
            let own = self.job_url.as_ref().map(Url::origin) == Some(url.origin());
            let mut headers = if own {
                self.headers.clone()
            } else {
                self.public_headers.clone()
            };
            if let Some(from) = headers.get(REFERER).and_then(|v| v.to_str().ok()) {
                match ndm_types::referer_for(from, &url).map(HeaderValue::try_from) {
                    Some(Ok(value)) => headers.insert(REFERER, value),
                    _ => headers.remove(REFERER),
                };
            }
            let resp = self
                .client
                .request(method.clone(), url)
                .headers(headers)
                .headers(extra.clone())
                .send()
                .await
                .map_err(from_reqwest)?;
            let Some(next) = redirect_target(&resp) else {
                return Ok(resp);
            };
            let refuse = |why: &str| Err(FetchError::fatal(ErrorClass::Permanent, why));
            if hops == MAX_REDIRECTS {
                return refuse("too many redirects");
            }
            match (resp.url().scheme(), next.scheme()) {
                ("https", "http") => return refuse("refusing https -> http redirect"),
                (_, "http" | "https") => {}
                _ => return refuse("redirect to an address that is not http or https"),
            }
            // (A playlist's driver refuses every inward address by itself, above.)
            if !self.public_only && self.reaches_inward(&next).await {
                return refuse(
                    "refusing a redirect from a public address to one on this device or its network",
                );
            }
            hops += 1;
            url = next;
        }
    }

    /// Whether a redirect to `next` leads from a public address into this machine or
    /// its networks. Its own host is where the person pointed it, wherever that is.
    async fn reaches_inward(&self, next: &Url) -> bool {
        let Some(job) = &self.job_url else {
            return false;
        };
        job.host() != next.host()
            && !is_local(job)
            && (is_local(next) || resolves_local(next).await)
            && !resolves_local(job).await
    }

    /// Resolve: HEAD first (cheap, may be unsupported), then `GET Range: bytes=0-0`
    /// which is authoritative for range support and validators.
    pub(crate) async fn resolve(&self, url: &Url) -> Result<Probe, FetchError> {
        let mut final_url = url.clone();
        let mut head_size = None;
        let mut head_validators = Validators::default();
        let mut head_cd = None;
        if let Ok(resp) = self.send(Method::HEAD, url, &HeaderMap::new()).await
            && resp.status().is_success()
        {
            final_url = resp.url().clone();
            // A HEAD size of 0 is not trusted: some servers/proxies answer 0 for HEAD.
            head_size = resp
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(header_u64)
                .filter(|&n| n > 0);
            head_validators = Validators::from_headers(resp.headers());
            head_cd = header_str(resp.headers(), &CONTENT_DISPOSITION);
        }

        let range = HeaderMap::from_iter([(RANGE, HeaderValue::from_static("bytes=0-0"))]);
        let resp = self.send(Method::GET, &final_url, &range).await?;
        let status = resp.status();
        let final_url = resp.url().clone();
        let h = resp.headers().clone();
        let mut validators = Validators::from_headers(&h);
        if validators == Validators::default() {
            validators = head_validators;
        }
        let cd = header_str(&h, &CONTENT_DISPOSITION).or(head_cd);
        let filename = filename::choose(cd.as_deref(), &final_url);
        let content_type = header_str(&h, &CONTENT_TYPE)
            .and_then(|v| v.split(';').next().map(|t| t.trim().to_ascii_lowercase()))
            .filter(|t| !t.is_empty());

        let (size, accepts_ranges) = match status {
            StatusCode::PARTIAL_CONTENT => {
                let cr = header_str(&h, &CONTENT_RANGE).and_then(|v| parse_content_range(&v));
                match cr {
                    Some(cr) if cr.first == 0 => (cr.total.or(head_size), true),
                    _ => {
                        return Err(FetchError::fatal(
                            ErrorClass::Protocol,
                            "range probe returned an invalid Content-Range",
                        ));
                    }
                }
            }
            StatusCode::OK => {
                let len = resp.content_length();
                // `Accept-Ranges: bytes` with a 200 means the server ignored *this* Range;
                // be conservative and fetch sequentially.
                (len, false)
            }
            StatusCode::RANGE_NOT_SATISFIABLE => {
                // Empty file: `bytes */0`.
                let total = header_str(&h, &CONTENT_RANGE).and_then(|v| parse_unsatisfied(&v));
                match total {
                    Some(0) => (Some(0), false),
                    _ => return Err(self.classify_status(status, &h)),
                }
            }
            _ => return Err(self.classify_status(status, &h)),
        };
        drop(resp);
        let _ = ACCEPT_RANGES; // advertised support is ignored on purpose; the probe decides
        Ok(Probe {
            final_url,
            size,
            accepts_ranges,
            validators,
            filename,
            content_type,
        })
    }

    /// One `HEAD` for the freshness check of a cached copy (cheap: no body,
    /// no range probe). Any non-success answer is an error.
    pub(crate) async fn head(&self, url: &Url) -> Result<(Validators, Option<u64>), FetchError> {
        let resp = self.send(Method::HEAD, url, &HeaderMap::new()).await?;
        if !resp.status().is_success() {
            return Err(self.classify_status(resp.status(), resp.headers()));
        }
        let size = resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(header_u64)
            .filter(|&n| n > 0);
        Ok((Validators::from_headers(resp.headers()), size))
    }

    /// Open `[pos, end)` of the file as a validated `206` response.
    pub(crate) async fn open_range(
        &self,
        url: &Url,
        validators: &Validators,
        total: u64,
        pos: u64,
        end: u64,
    ) -> Result<Response, FetchError> {
        let value = |v: String| {
            HeaderValue::try_from(v)
                .map_err(|e| FetchError::fatal(ErrorClass::Permanent, e.to_string()))
        };
        let mut extra = HeaderMap::new();
        extra.insert(RANGE, value(format!("bytes={}-{}", pos, end - 1))?);
        if let Some(v) = validators.if_range() {
            extra.insert(IF_RANGE, value(v)?);
        }
        let resp = self.send(Method::GET, url, &extra).await?;
        let status = resp.status();
        let seen = Validators::from_headers(resp.headers());
        match status {
            StatusCode::PARTIAL_CONTENT => {
                let cr = header_str(resp.headers(), &CONTENT_RANGE)
                    .and_then(|v| parse_content_range(&v))
                    .ok_or(FetchError::Restart(RestartReason::NoRanges))?;
                if cr.first != pos {
                    tracing::warn!(
                        requested = pos,
                        got = cr.first,
                        "206 with wrong Content-Range start"
                    );
                    return Err(FetchError::Restart(RestartReason::NoRanges));
                }
                if cr.total.is_some_and(|t| t != total) {
                    return Err(FetchError::Restart(RestartReason::SizeChanged));
                }
                if validators.conflicts_with(&seen) {
                    return Err(FetchError::Restart(RestartReason::ValidatorChanged));
                }
                Ok(resp)
            }
            StatusCode::OK => {
                // A full body for a ranged request: the file changed (If-Range
                // failed) or the server ignores ranges. Never write it at an offset.
                if validators.conflicts_with(&seen) {
                    Err(FetchError::Restart(RestartReason::ValidatorChanged))
                } else if resp.content_length().is_some_and(|l| l != total) {
                    Err(FetchError::Restart(RestartReason::SizeChanged))
                } else {
                    Err(FetchError::Restart(RestartReason::NoRanges))
                }
            }
            StatusCode::RANGE_NOT_SATISFIABLE => {
                Err(FetchError::Restart(RestartReason::RangeNotSatisfiable))
            }
            _ => Err(self.classify_status(status, resp.headers())),
        }
    }

    /// Open the whole file with a plain GET (no `Range`).
    pub(crate) async fn open_plain(
        &self,
        url: &Url,
        validators: &Validators,
        expected: Option<u64>,
    ) -> Result<Response, FetchError> {
        let resp = self.send(Method::GET, url, &HeaderMap::new()).await?;
        let status = resp.status();
        if status != StatusCode::OK {
            return Err(self.classify_status(status, resp.headers()));
        }
        let seen = Validators::from_headers(resp.headers());
        if validators.conflicts_with(&seen) {
            return Err(FetchError::Restart(RestartReason::ValidatorChanged));
        }
        if let (Some(l), Some(e)) = (resp.content_length(), expected)
            && l != e
        {
            return Err(FetchError::Restart(RestartReason::SizeChanged));
        }
        Ok(resp)
    }

    /// A `GET`, of `range` (`(offset, length)`) if given. The answer is returned
    /// whatever its status.
    pub(crate) async fn get(
        &self,
        url: &Url,
        range: Option<(u64, u64)>,
    ) -> Result<Response, FetchError> {
        let mut extra = HeaderMap::new();
        if let Some((offset, len)) = range {
            let last = offset.saturating_add(len.saturating_sub(1));
            let value = HeaderValue::try_from(format!("bytes={offset}-{last}"))
                .map_err(|e| FetchError::fatal(ErrorClass::Permanent, e.to_string()))?;
            extra.insert(RANGE, value);
        }
        self.send(Method::GET, url, &extra).await
    }

    /// Error policy table (architecture §4.4) for HTTP statuses.
    pub(crate) fn classify_status(&self, status: StatusCode, h: &HeaderMap) -> FetchError {
        let code = status.as_u16();
        match code {
            408 | 425 | 429 | 500 | 502 | 503 | 504 => FetchError::Transient {
                msg: format!("HTTP {code}"),
                retry_after: parse_retry_after(h, self.retry_after_cap),
            },
            401 | 403 => FetchError::fatal(
                ErrorClass::NeedsInput,
                format!("HTTP {code}: link expired or credentials needed"),
            ),
            404 | 410 | 451 => FetchError::fatal(ErrorClass::Permanent, format!("HTTP {code}")),
            _ if status.is_server_error() => FetchError::Transient {
                msg: format!("HTTP {code}"),
                retry_after: parse_retry_after(h, self.retry_after_cap),
            },
            _ => FetchError::fatal(ErrorClass::Permanent, format!("unexpected HTTP {code}")),
        }
    }
}

/// Whether the address is of this machine or a network it is on, as far as the
/// address itself tells (for what a name resolves to, see [`resolves_local`]).
pub(crate) fn is_local(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => local_v4(ip),
        Some(Host::Ipv6(ip)) => local_v6(ip),
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost") || name.ends_with(".local")
        }
        None => true,
    }
}

fn local_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        // Shared address space (RFC 6598).
        || (a == 100 && (64..128).contains(&b))
}

fn local_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // Unique local (fc00::/7), link local and site local (fe80::/9).
        || first & 0xfe00 == 0xfc00
        || first & 0xff80 == 0xfe80
        // `::ffff:a.b.c.d` and the older `::a.b.c.d`.
        || ip.to_ipv4().is_some_and(local_v4)
}

/// Whether a name resolves to an address of this machine or its networks. A name that
/// does not resolve here (a proxy may still know it) does not.
async fn resolves_local(url: &Url) -> bool {
    let Some(Host::Domain(name)) = url.host() else {
        return is_local(url);
    };
    let port = url.port_or_known_default().unwrap_or(0);
    tokio::net::lookup_host((name, port))
        .await
        .is_ok_and(|mut found| {
            found.any(|a| match a.ip() {
                IpAddr::V4(ip) => local_v4(ip),
                IpAddr::V6(ip) => local_v6(ip),
            })
        })
}

/// Where a redirect response points, without any `user:password@`. `None` if it
/// is no redirect or has no usable `Location`.
fn redirect_target(resp: &Response) -> Option<Url> {
    if !matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let location = std::str::from_utf8(resp.headers().get(LOCATION)?.as_bytes()).ok()?;
    let mut next = resp.url().join(location).ok()?;
    let _ = next.set_username("");
    let _ = next.set_password(None);
    Some(next)
}

/// The `Authorization` value for the `user:password@` of `url`, if it has one.
fn basic_auth(url: &Url) -> Option<HeaderValue> {
    use base64::Engine as _;
    if url.username().is_empty() && url.password().is_none() {
        return None;
    }
    let mut plain: Vec<u8> = percent_encoding::percent_decode_str(url.username()).collect();
    plain.push(b':');
    plain.extend(percent_encoding::percent_decode_str(
        url.password().unwrap_or_default(),
    ));
    let encoded = base64::engine::general_purpose::STANDARD.encode(plain);
    let mut value = HeaderValue::try_from(format!("Basic {encoded}")).ok()?;
    value.set_sensitive(true);
    Some(value)
}

fn header_str(h: &HeaderMap, name: &HeaderName) -> Option<String> {
    h.get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

fn header_u64(v: &HeaderValue) -> Option<u64> {
    v.to_str().ok()?.trim().parse().ok()
}

/// Classify a transport error: TLS validation failures and unusable requests are
/// permanent, everything else (timeouts, resets, DNS) is transient. The message names
/// the host only: the whole address may carry a signature or a login, and messages are
/// logged and stored.
pub(crate) fn from_reqwest(e: reqwest::Error) -> FetchError {
    use std::error::Error as _;
    let host = e.url().and_then(Url::host_str).map(str::to_owned);
    let e = e.without_url();
    let mut chain = match host {
        Some(host) => format!("{host}: {e}"),
        None => e.to_string(),
    };
    let mut src = e.source();
    while let Some(s) = src {
        chain.push_str(": ");
        chain.push_str(&s.to_string());
        src = s.source();
    }
    let lower = chain.to_ascii_lowercase();
    if e.is_builder() {
        FetchError::fatal(ErrorClass::Permanent, chain)
    } else if lower.contains("certificate") || lower.contains("invalid peer") {
        FetchError::fatal(
            ErrorClass::Permanent,
            format!("{}: {chain}", ndm_types::TLS_FAILED),
        )
    } else {
        FetchError::transient(chain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_parsing() {
        assert_eq!(
            parse_content_range("bytes 0-99/1000"),
            Some(ContentRange {
                first: 0,
                last: 99,
                total: Some(1000)
            })
        );
        assert_eq!(
            parse_content_range("bytes 5-5/*"),
            Some(ContentRange {
                first: 5,
                last: 5,
                total: None
            })
        );
        assert_eq!(parse_content_range("bytes */100"), None);
        assert_eq!(parse_content_range("bytes 9-1/10"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_content_range("bytes a-b/c"), None);
        assert_eq!(parse_unsatisfied("bytes */0"), Some(0));
    }

    #[test]
    fn retry_after_forms() {
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, HeaderValue::from_static("7"));
        assert_eq!(
            parse_retry_after(&h, Duration::from_secs(60)),
            Some(Duration::from_secs(7))
        );
        assert_eq!(
            parse_retry_after(&h, Duration::from_secs(3)),
            Some(Duration::from_secs(3))
        );
        h.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert_eq!(
            parse_retry_after(&h, Duration::from_secs(60)),
            Some(Duration::ZERO)
        );
        h.insert(RETRY_AFTER, HeaderValue::from_static("soon"));
        assert_eq!(parse_retry_after(&h, Duration::from_secs(60)), None);
    }

    #[test]
    fn validator_rules() {
        let v1 = Validators {
            etag: Some("\"a\"".into()),
            last_modified: Some("d1".into()),
        };
        let same = v1.clone();
        let new_etag = Validators {
            etag: Some("\"b\"".into()),
            last_modified: Some("d1".into()),
        };
        let only_lm_changed = Validators {
            etag: None,
            last_modified: Some("d2".into()),
        };
        assert!(!v1.conflicts_with(&same));
        assert!(v1.conflicts_with(&new_etag));
        assert!(v1.conflicts_with(&only_lm_changed));
        assert!(!v1.conflicts_with(&Validators::default()));
        assert_eq!(v1.if_range().as_deref(), Some("\"a\""));
        let weak = Validators {
            etag: Some("W/\"a\"".into()),
            last_modified: Some("d1".into()),
        };
        assert_eq!(weak.if_range().as_deref(), Some("d1"));
        assert_eq!(Validators::default().if_range(), None);
        // `confirms` needs positive proof.
        assert!(v1.confirms(&same));
        assert!(!v1.confirms(&Validators::default()));
        assert!(!v1.confirms(&new_etag));
        let lm_only = Validators {
            etag: None,
            last_modified: Some("d1".into()),
        };
        assert!(lm_only.confirms(&lm_only.clone()));
        assert!(!Validators::default().confirms(&Validators::default()));
    }

    #[test]
    fn local_addresses() {
        let local = [
            "http://127.0.0.1/",
            "http://127.1/",
            "http://2130706433/",
            "http://10.1.2.3/",
            "http://172.16.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[::]/",
            "http://[fe80::1]/",
            "http://[fd00::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:192.168.0.1]/",
            "http://localhost/",
            "http://LOCALHOST./",
            "http://a.localhost/",
            "http://router.local/",
        ];
        for a in local {
            assert!(is_local(&Url::parse(a).expect("url")), "{a}");
        }
        for a in [
            "http://example.com/",
            "http://8.8.8.8/",
            "http://100.128.0.1/",
            "http://[2001:4860::1]/",
            "http://localhost.example.com/",
        ] {
            assert!(!is_local(&Url::parse(a).expect("url")), "{a}");
        }
    }

    #[tokio::test]
    async fn an_error_names_the_host_and_no_more() {
        let cfg = EngineConfig {
            no_proxy: true,
            ..EngineConfig::default()
        };
        // Nothing listens here.
        let url = Url::parse("http://127.0.0.1:1/secret/path?sig=hunter2").expect("url");
        let e = build_client(&cfg)
            .expect("client")
            .get(url)
            .send()
            .await
            .expect_err("refused");
        let shown = from_reqwest(e).message();
        assert!(shown.starts_with("127.0.0.1: "), "{shown}");
        assert!(
            !shown.contains("hunter2") && !shown.contains("secret"),
            "{shown}"
        );
    }

    #[tokio::test]
    async fn only_a_public_address_is_kept_from_redirecting_inward() {
        let http = |job: &str| {
            let client = build_client(&EngineConfig::default()).expect("client");
            HttpDriver::new(client, &[], Duration::ZERO)
                .unwrap_or_else(|_| panic!("driver"))
                .with_origin(&Url::parse(job).expect("url"))
        };
        let to = |u: &str| Url::parse(u).expect("url");
        // `.invalid` never resolves: a public address as far as anyone can tell.
        let public = http("http://site.invalid/f");
        for inward in [
            "http://127.0.0.1/",
            "http://192.168.1.1/",
            "http://[::1]/",
            "http://localhost/",
        ] {
            assert!(public.reaches_inward(&to(inward)).await, "{inward}");
        }
        assert!(!public.reaches_inward(&to("http://other.invalid/")).await);
        assert!(!public.reaches_inward(&to("http://8.8.8.8/")).await);
        for own in ["http://192.168.1.2/f", "http://localhost/f"] {
            assert!(!http(own).reaches_inward(&to("http://127.0.0.1/")).await);
        }
    }

    #[test]
    fn client_builds_with_rustls() {
        let cfg = EngineConfig {
            no_proxy: true,
            ..EngineConfig::default()
        };
        build_client(&cfg).expect("client");
    }
}
