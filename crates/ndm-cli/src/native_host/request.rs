//! From the extension's "add" message to a [`JobRequest`], and the rules the
//! host enforces on what the browser sends (cookie scope above all).

use std::path::PathBuf;

use ndm_types::{Cookies, JobRequest, Source};
use serde::Deserialize;
use url::Url;

/// At most this many cookies are accepted for one download.
const MAX_COOKIES: usize = 64;
/// Longest header value (referrer, user agent) passed on.
const MAX_HEADER: usize = 2048;

/// One cookie as `chrome.cookies` describes it. Never printed: see the `Debug` impl.
#[derive(Clone, Deserialize)]
pub struct CookieIn {
    pub name: String,
    pub value: String,
    /// `Domain` of the cookie (with or without a leading dot).
    #[serde(default)]
    pub domain: Option<String>,
    /// The cookie has no `Domain`: it belongs to exactly the host that set it.
    #[serde(default)]
    pub host_only: bool,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub secure: bool,
}

impl std::fmt::Debug for CookieIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CookieIn(<redacted>)")
    }
}

/// The "add" message.
#[derive(Debug, Clone, Deserialize)]
pub struct AddMsg {
    pub url: String,
    /// What the browser would have called the file. Informational: the daemon
    /// names the file from the server's answer.
    #[serde(default)]
    #[allow(dead_code)]
    pub filename: Option<String>,
    #[serde(default)]
    pub referrer: Option<String>,
    /// The page the link was on (kept by the extension, not by the daemon).
    #[serde(default)]
    pub page_url: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub cookies: Vec<CookieIn>,
    /// What the browser is receiving: NDM's answer is checked against it.
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub mime: Option<String>,
    /// A failed download this one replaces (the "get a new link" flow).
    #[serde(default)]
    pub replaces: Option<String>,
    /// Start again even if the same download already exists.
    #[serde(default)]
    pub force: bool,
    /// For a video in pieces: what the page calls it.
    #[serde(default)]
    pub name: Option<String>,
}

/// A request the host refuses, with a code the extension can switch on.
#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

impl Refusal {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// What was built, plus how many cookies were kept and dropped (numbers only).
pub struct Built {
    pub request: JobRequest,
    pub cookies_sent: usize,
    pub cookies_dropped: usize,
}

/// Build the request. `dir` is where the file goes.
pub fn build(msg: &AddMsg, dir: PathBuf) -> Result<Built, Refusal> {
    let url = Url::parse(msg.url.trim())
        .map_err(|_| Refusal::new("bad_url", "That is not a web address."))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Refusal::new(
            "unsupported_scheme",
            format!("NDM downloads http and https links, not {}:", url.scheme()),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| Refusal::new("bad_url", "That web address has no host."))?
        .to_ascii_lowercase();
    let mut req = JobRequest::http_to_dir(url.as_str(), dir)
        .map_err(|e| Refusal::new("bad_url", e.to_string()))?;
    // A video in pieces is saved as the video. Nothing opens to ask: the usual quality.
    if ndm_view::video::is_playlist(url.as_str()) {
        // Also by the page, which is not always sent on as the referrer.
        let pages = [msg.referrer.as_deref(), msg.page_url.as_deref()];
        if pages.into_iter().flatten().any(ndm_view::video::is_closed) {
            let why = ndm_view::Strings::en_us().t("video-closed");
            return Err(Refusal::new("video_refused", why));
        }
        req.source = Source::Hls {
            url: url.clone(),
            height: Some(ndm_view::video::USUAL_HEIGHT),
            name: msg
                .name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty() && n.len() <= MAX_HEADER)
                .map(str::to_owned),
        };
    }

    if let Some(r) = referrer_header(msg.referrer.as_deref(), &url) {
        req.headers.push(("Referer".into(), r));
    }
    if let Some(ua) = msg.user_agent.as_deref().map(str::trim)
        && !ua.is_empty()
        && ua.len() <= MAX_HEADER
        && !ua.chars().any(char::is_control)
    {
        req.headers.push(("User-Agent".into(), ua.to_owned()));
    }

    let mut jar = Cookies::default();
    let mut sent = 0;
    for c in &msg.cookies {
        if sent < MAX_COOKIES
            && let Some(line) = cookie_line(c, &url, &host)
        {
            jar.push(line);
            sent += 1;
        }
    }
    req.cookies = jar;
    Ok(Built {
        request: req,
        cookies_sent: sent,
        cookies_dropped: msg.cookies.len() - sent,
    })
}

/// The referrer to send: http(s) only, no fragment, never from https to http, and only
/// the origin when the download is on another site.
fn referrer_header(referrer: Option<&str>, target: &Url) -> Option<String> {
    let mut r = Url::parse(referrer?.trim()).ok()?;
    if !matches!(r.scheme(), "http" | "https") {
        return None;
    }
    r.set_fragment(None);
    let _ = r.set_username("");
    let _ = r.set_password(None);
    let s = ndm_types::referer_for(r.as_str(), target)?;
    (s.len() <= MAX_HEADER).then_some(s)
}

/// Whether a cookie of `domain` may be sent to `host` (RFC 6265 domain match,
/// and a bare top-level name such as `com` never matches).
pub fn domain_matches(host: &str, domain: &str) -> bool {
    let d = domain.trim_start_matches('.').to_ascii_lowercase();
    if d.is_empty() {
        return false;
    }
    if host == d {
        return true;
    }
    host.ends_with(&format!(".{d}")) && d.contains('.') && host.parse::<std::net::IpAddr>().is_err()
}

fn path_matches(url_path: &str, cookie_path: &str) -> bool {
    if cookie_path == "/" || url_path == cookie_path {
        return true;
    }
    url_path.starts_with(cookie_path)
        && (cookie_path.ends_with('/') || url_path[cookie_path.len()..].starts_with('/'))
}

fn plain(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() || c == ';')
}

/// One `Set-Cookie`-style line for the job's jar, or `None` if the cookie is
/// not for this URL. This is the enforcement point of "cookies only for the
/// download's own site": whatever the extension sends, other hosts' cookies
/// are dropped here.
fn cookie_line(c: &CookieIn, url: &Url, host: &str) -> Option<String> {
    if c.name.is_empty() || c.name.contains('=') || !plain(&c.name) || !plain(&c.value) {
        return None;
    }
    if c.secure && url.scheme() != "https" {
        return None;
    }
    let path = c.path.as_deref().filter(|p| p.starts_with('/'));
    if let Some(p) = path
        && (!plain(p) || !path_matches(url.path(), p))
    {
        return None;
    }
    let domain = c.domain.as_deref().map(|d| d.trim_start_matches('.'));
    match (c.host_only, domain) {
        (true, Some(d)) if !d.eq_ignore_ascii_case(host) => None,
        (true, _) | (_, None) => Some(with_scope(format!("{}={}", c.name, c.value), path, c)),
        (false, Some(d)) => {
            if !domain_matches(host, d) || !plain(d) {
                return None;
            }
            let line = format!("{}={}; Domain={}", c.name, c.value, d.to_ascii_lowercase());
            Some(with_scope(line, path, c))
        }
    }
}

/// `line` with the cookie's `Path` and `Secure`, so that the jar keeps to them.
fn with_scope(mut line: String, path: Option<&str>, c: &CookieIn) -> String {
    if let Some(p) = path {
        line.push_str("; Path=");
        line.push_str(p);
    }
    if c.secure {
        line.push_str("; Secure");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::needless_pass_by_value)]
    fn msg(url: &str, cookies: serde_json::Value) -> AddMsg {
        serde_json::from_value(serde_json::json!({"url": url, "cookies": cookies}))
            .expect("valid message")
    }

    fn lines(b: &Built) -> Vec<String> {
        b.request.cookies.iter().map(str::to_owned).collect()
    }

    #[test]
    fn only_cookies_for_the_download_host_survive() {
        let m = msg(
            "https://files.example.com/a/b.zip",
            serde_json::json!([
                {"name": "sid", "value": "1", "domain": "files.example.com", "host_only": true, "path": "/"},
                {"name": "pref", "value": "2", "domain": ".example.com", "path": "/a"},
                {"name": "evil", "value": "3", "domain": ".evil.com", "path": "/"},
                {"name": "other", "value": "4", "domain": "notexample.com"},
                {"name": "tld", "value": "5", "domain": ".com"},
                {"name": "sub", "value": "6", "domain": "cdn.example.com", "host_only": true},
                {"name": "wrongpath", "value": "7", "domain": ".example.com", "path": "/x"},
            ]),
        );
        let b = build(&m, PathBuf::from("/tmp")).expect("built");
        assert_eq!(
            lines(&b),
            ["sid=1; Path=/", "pref=2; Domain=example.com; Path=/a"]
        );
        assert_eq!((b.cookies_sent, b.cookies_dropped), (2, 5));
    }

    #[test]
    fn secure_cookies_stay_off_plain_http_and_junk_is_refused() {
        let m = msg(
            "http://example.com/f",
            serde_json::json!([
                {"name": "s", "value": "1", "domain": "example.com", "secure": true},
                {"name": "a;b", "value": "1"},
                {"name": "c", "value": "x\r\nSet-Cookie: y=1"},
                {"name": "", "value": "1"},
                {"name": "ok", "value": "1", "domain": "example.com", "host_only": true},
            ]),
        );
        let b = build(&m, PathBuf::from("/tmp")).expect("built");
        assert_eq!(lines(&b), ["ok=1"]);
    }

    #[test]
    fn a_login_only_for_this_host_keeps_its_limits() {
        let m = msg(
            "https://example.com/a/f",
            serde_json::json!([{"name": "s", "value": "1", "domain": "example.com",
                "host_only": true, "path": "/a", "secure": true}]),
        );
        let b = build(&m, PathBuf::from("/tmp")).expect("built");
        assert_eq!(lines(&b), ["s=1; Path=/a; Secure"]);
    }

    #[test]
    fn ip_hosts_and_port_numbers() {
        assert!(domain_matches("192.168.1.2", "192.168.1.2"));
        assert!(!domain_matches("192.168.1.2", "1.2"));
        assert!(domain_matches("a.b.example.com", "example.com"));
        assert!(!domain_matches("example.com", "a.example.com"));
    }

    #[test]
    fn debug_output_never_shows_cookie_contents() {
        let m = msg(
            "https://example.com/f",
            serde_json::json!([{"name": "session", "value": "hunter2", "domain": "example.com"}]),
        );
        let shown = format!("{m:?}");
        assert!(
            !shown.contains("hunter2") && !shown.contains("session"),
            "{shown}"
        );
        let b = build(&m, PathBuf::from("/tmp")).expect("built");
        let shown = format!("{:?}", b.request);
        assert!(!shown.contains("hunter2"), "{shown}");
    }

    #[test]
    fn referrer_and_agent_become_headers_with_the_usual_limits() {
        let mut m = msg("https://example.com/f", serde_json::json!([]));
        m.referrer = Some("https://user:pw@example.org/page?q=1#frag".into());
        m.user_agent = Some("Mozilla/5.0 test".into());
        let b = build(&m, PathBuf::from("/tmp")).expect("built");
        assert_eq!(
            b.request.headers,
            [
                ("Referer".to_owned(), "https://example.org/".to_owned()),
                ("User-Agent".to_owned(), "Mozilla/5.0 test".to_owned())
            ]
        );
        // the download's own site still learns the page
        m.referrer = Some("https://user:pw@example.com/page?q=1#frag".into());
        let b = build(&m, PathBuf::from("/tmp")).expect("built");
        assert_eq!(b.request.headers[0].1, "https://example.com/page?q=1");
        // an https page does not leak its address to a plain http server
        let mut m = msg("http://example.com/f", serde_json::json!([]));
        m.referrer = Some("https://example.org/page".into());
        assert!(
            build(&m, PathBuf::from("/tmp"))
                .expect("built")
                .request
                .headers
                .is_empty()
        );
    }

    #[test]
    fn a_video_in_pieces_is_taken_as_the_video() {
        let mut m = msg("https://example.com/v/film.m3u8?t=1", serde_json::json!([]));
        m.name = Some(" A film ".into());
        let b = build(&m, PathBuf::from("/tmp")).expect("built");
        let Source::Hls { height, name, .. } = &b.request.source else {
            panic!("a video: {:?}", b.request.source)
        };
        assert_eq!((*height, name.as_deref()), (Some(1080), Some("A film")));
        let b = build(
            &msg("https://example.com/film.mpd", serde_json::json!([])),
            PathBuf::from("/tmp"),
        );
        assert!(b.expect("built").request.source.is_hls());
        let b = build(
            &msg("https://example.com/film.mp4", serde_json::json!([])),
            PathBuf::from("/tmp"),
        );
        assert!(!b.expect("built").request.source.is_hls());
    }

    #[test]
    fn other_schemes_are_refused() {
        for u in [
            "ftp://example.com/f",
            "file:///etc/passwd",
            "javascript:1",
            "nonsense",
        ] {
            let err = build(&msg(u, serde_json::json!([])), PathBuf::from("/tmp"))
                .err()
                .expect("refused");
            assert!(matches!(err.code, "bad_url" | "unsupported_scheme"), "{u}");
        }
    }
}
