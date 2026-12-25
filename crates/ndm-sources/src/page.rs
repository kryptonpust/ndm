//! The files a web page links to, so that a person can tick what to download.
//!
//! [`read`] looks only at the HTML it is given (the tokenizer, no tree, no scripts run);
//! [`look`] fetches a page first and then [`measure`]s it: `HEAD` requests, never `GET`,
//! for the sizes and to find out which of the unclear links are files.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::{Rawtext, Rcdata, ScriptData};
use html5ever::tokenizer::{
    BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
    TokenizerResult,
};
use percent_encoding::percent_decode_str;
use reqwest::header::{
    CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, LOCATION,
};
use reqwest::{Client, StatusCode, redirect};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};
use url::{Host, Url};

use crate::{MAX_FILES, SourceError, is_plain_name};

/// Most links without a telling name that are kept to be asked about.
const MAX_MAYBE: usize = 20;
/// Longest file name, in bytes.
const MAX_NAME: usize = 200;
/// Longest title, and most text of a link looked at, in characters.
const MAX_TEXT: usize = 200;
/// Most HTML read of one page.
const MAX_HTML: usize = 8 << 20;
/// Most redirects one `HEAD` follows.
const MAX_HOPS: usize = 10;

/// Extensions of pictures.
const PICTURES: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "avif", "heic", "bmp", "tif", "tiff", "svg", "psd", "raw",
];

/// Extensions, besides pictures, video and audio, that mean "a file to download".
/// Pages, scripts, style sheets and fonts are left out on purpose.
const FILES: &[&str] = &[
    // Documents and text.
    "pdf",
    "txt",
    "md",
    "doc",
    "docx",
    "odt",
    "rtf",
    "epub",
    "mobi",
    "azw3",
    "xls",
    "xlsx",
    "ods",
    "csv",
    "ppt",
    "pptx",
    "odp",
    "json",
    "xml",
    "srt",
    "sub",
    "vtt",
    // Archives.
    "zip",
    "rar",
    "7z",
    "tar",
    "gz",
    "tgz",
    "bz2",
    "xz",
    "txz",
    "zst",
    "lz4",
    "br",
    "lzma",
    "cab",
    // Disk images.
    "iso",
    "img",
    "vhd",
    "vhdx",
    "vmdk",
    "qcow2",
    "ova",
    // Programs.
    "exe",
    "msi",
    "msix",
    "msixbundle",
    "deb",
    "rpm",
    "apk",
    "xapk",
    "aab",
    "ipa",
    "dmg",
    "pkg",
    "appimage",
    "flatpak",
    "snap",
    "jar",
    "run",
    "bin",
    "whl",
    "xpi",
    "crx",
    // Models and data.
    "gguf",
    "ggml",
    "safetensors",
    "onnx",
    "pt",
    "pth",
    "ckpt",
    "parquet",
    "arrow",
    "h5",
    "npz",
    "tflite",
    // Torrents, signatures and checksums.
    "torrent",
    "sig",
    "asc",
    "sha1",
    "sha256",
    "sha512",
    "sha256sum",
    "md5",
];

/// One file a page links to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageFile {
    /// An `http`, `https` or `magnet` address, without a fragment.
    pub url: Url,
    /// A plain file name, safe on every system.
    pub name: String,
    /// Size in bytes, if a server said.
    pub size: Option<u64>,
    /// An image: usually a part of the page.
    pub picture: bool,
}

/// What a page links to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Page {
    /// The page's title, on one line; empty if it has none.
    pub title: String,
    /// The files, in the page's order.
    pub files: Vec<PageFile>,
    /// Links that may be files: only a server can tell. See [`measure`].
    pub maybe: Vec<PageFile>,
}

/// What an address turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look {
    /// The link is a file, not a page.
    File,
    /// A page, and what it links to.
    Page(Page),
}

/// A link as written in the page, before it is resolved.
struct Link {
    href: String,
    how: How,
}

enum How {
    /// `a` or `area`: a file only if something says so.
    Anchor {
        download: Option<String>,
        text: String,
    },
    /// `img`: always listed, as a picture.
    Image,
    /// `video`, `audio`, `source`, `track`: always listed.
    Media,
}

/// Collects what [`read`] needs from the tokens.
#[derive(Default)]
struct Sink {
    links: Vec<Link>,
    base: Option<String>,
    title: String,
    in_title: bool,
    seen_title: bool,
    /// The `a` whose text is being read, as an index into `links`.
    open: Option<usize>,
}

impl Sink {
    fn tag(&mut self, tag: &Tag) -> TokenSinkResult<()> {
        let name: &str = &tag.name;
        let attr = |wanted: &str| {
            tag.attrs
                .iter()
                .find(|a| &*a.name.local == wanted)
                .map(|a| a.value.to_string())
        };
        if tag.kind == TagKind::EndTag {
            match name {
                "a" => self.open = None,
                "title" => self.in_title = false,
                _ => {}
            }
            return TokenSinkResult::Continue;
        }
        let link = match name {
            "a" | "area" => {
                if name == "a" {
                    self.open = None;
                }
                attr("href").map(|href| {
                    let how = How::Anchor {
                        download: attr("download"),
                        text: String::new(),
                    };
                    (href, how)
                })
            }
            "img" => attr("src").map(|src| (src, How::Image)),
            "video" | "audio" | "source" | "track" => attr("src").map(|src| (src, How::Media)),
            "base" => {
                if self.base.is_none() {
                    self.base = attr("href");
                }
                None
            }
            _ => None,
        };
        if let Some((href, how)) = link
            && !href.trim().is_empty()
        {
            if name == "a" {
                self.open = Some(self.links.len());
            }
            self.links.push(Link { href, how });
        }
        // Without a tree builder the sink must say where text is not markup, or a link
        // written inside a script would be taken for one.
        match name {
            "script" => TokenSinkResult::RawData(ScriptData),
            // Inline SVG may close these in the same tag.
            _ if tag.self_closing => TokenSinkResult::Continue,
            "title" => {
                self.in_title = !self.seen_title;
                self.seen_title = true;
                TokenSinkResult::RawData(Rcdata)
            }
            "textarea" => TokenSinkResult::RawData(Rcdata),
            "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                TokenSinkResult::RawData(Rawtext)
            }
            "plaintext" => TokenSinkResult::Plaintext,
            _ => TokenSinkResult::Continue,
        }
    }

    fn text(&mut self, chunk: &str) {
        // Enough for any title or link text; a page cannot make us hoard more.
        let room = |s: &str| s.len() < MAX_TEXT * 8;
        if self.in_title {
            if room(&self.title) {
                self.title.push_str(chunk);
            }
        } else if let Some(Link {
            how: How::Anchor { text, .. },
            ..
        }) = self.open.and_then(|i| self.links.get_mut(i))
            && room(text)
        {
            text.push_str(chunk);
        }
    }
}

impl TokenSink for Sink {
    type Handle = ();

    fn process_token(&mut self, token: Token, _line: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) => return self.tag(&tag),
            Token::CharacterTokens(chunk) => self.text(&chunk),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

fn tokenize(html: &str) -> Sink {
    let mut input = BufferQueue::default();
    input.push_back(StrTendril::from_slice(
        html.strip_prefix('\u{feff}').unwrap_or(html),
    ));
    let mut tokenizer = Tokenizer::new(Sink::default(), TokenizerOpts::default());
    while let TokenizerResult::Script(()) = tokenizer.feed(&mut input) {}
    tokenizer.end();
    tokenizer.sink
}

fn without_fragment(mut url: Url) -> Url {
    url.set_fragment(None);
    url
}

fn is_web(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.has_host()
}

fn extension(name: &str) -> Option<String> {
    Some(name.rsplit_once('.')?.1.to_ascii_lowercase())
}

fn is_picture(name: &str) -> bool {
    extension(name).is_some_and(|e| PICTURES.contains(&e.as_str()))
}

/// Whether a name ends like a file worth downloading.
fn is_file_name(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    let tarred = stem.to_ascii_lowercase().ends_with(".tar")
        && !matches!(ext.as_str(), "html" | "htm" | "php");
    ndm_types::media::media_type(name).is_some()
        || PICTURES.contains(&ext.as_str())
        || FILES.contains(&ext.as_str())
        || tarred
}

/// The last non-empty path segment, percent-decoded.
fn last_segment(url: &Url) -> Option<String> {
    let segment = url.path_segments()?.rfind(|s| !s.is_empty())?;
    Some(percent_decode_str(segment).decode_utf8_lossy().into_owned())
}

/// The name in the address that says it is a file: the last path segment, else the last
/// part of a query value (`get.php?file=setup.exe`).
fn named_file(url: &Url) -> Option<String> {
    last_segment(url).filter(|n| is_file_name(n)).or_else(|| {
        url.query_pairs().find_map(|(_, value)| {
            // Another site's address is not a file, though `.br` or `.zip` may end it.
            if Url::parse(&value).is_ok_and(|u| u.has_host() && u.path() == "/") {
                return None;
            }
            let last = value.rsplit(['/', '\\']).next()?;
            is_file_name(last).then(|| last.to_string())
        })
    })
}

/// `name` cut to at most `max` bytes on a character boundary, keeping a short extension.
fn shorten(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let (stem, ext) = split_extension(name);
    let ext = if ext.len() <= 20 { ext } else { "" };
    let stem = if ext.is_empty() { name } else { stem };
    let mut keep = (max - ext.len()).min(stem.len());
    while !stem.is_char_boundary(keep) {
        keep -= 1;
    }
    format!("{}{ext}", &stem[..keep])
}

/// `("name", ".tar.gz")`; the extension is empty if there is none.
fn split_extension(name: &str) -> (&str, &str) {
    let Some(mut at) = name.rfind('.').filter(|&i| i > 0) else {
        return (name, "");
    };
    if at > 4
        && name
            .get(at - 4..at)
            .is_some_and(|t| t.eq_ignore_ascii_case(".tar"))
    {
        at -= 4;
    }
    name.split_at(at)
}

/// Untrusted text as a file name that is safe on every system, if anything is left.
fn plain_name(raw: &str) -> Option<String> {
    let replaced: String = raw
        .chars()
        .map(|c| {
            // The last two ranges reorder text and can disguise an extension.
            if c.is_control()
                || "\\/:*?\"<>|".contains(c)
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = replaced.trim().trim_start_matches('.').trim_start();
    // One byte is kept spare for the `_` below.
    let short = shorten(trimmed, MAX_NAME - 1);
    let mut name = short.trim_end_matches(['.', ' ']).to_string();
    if name.is_empty() {
        return None;
    }
    // `CON .txt` is as much a device to Windows as `CON.txt`.
    let stem = name.split('.').next().unwrap_or("").trim_end();
    if !is_plain_name(&name) || !is_plain_name(stem) {
        name.insert(0, '_');
    }
    is_plain_name(&name).then_some(name)
}

/// A name for `url`, from the first of `preferred`, the address and the host that will do.
fn name_for(preferred: Option<&str>, url: &Url) -> String {
    preferred
        .and_then(plain_name)
        .or_else(|| named_file(url).as_deref().and_then(plain_name))
        .or_else(|| last_segment(url).as_deref().and_then(plain_name))
        .or_else(|| url.host_str().and_then(plain_name))
        .unwrap_or_else(|| "download".to_string())
}

/// Gives each file a name of its own, without regard to case: `name (2).ext`.
#[derive(Default)]
struct Names {
    taken: HashSet<String>,
    next: HashMap<String, usize>,
}

impl Names {
    fn claim(&mut self, name: &str) -> String {
        let key = name.to_lowercase();
        if self.taken.insert(key.clone()) {
            return name.to_string();
        }
        let n = self.next.entry(key).or_insert(2);
        loop {
            let number = format!(" ({n})");
            *n += 1;
            let (stem, ext) = split_extension(name);
            let ext = if ext.len() <= 20 { ext } else { "" };
            let stem = if ext.is_empty() { name } else { stem };
            let mut keep = stem.len().min(MAX_NAME - ext.len() - number.len());
            while !stem.is_char_boundary(keep) {
                keep -= 1;
            }
            let candidate = format!("{}{number}{ext}", &stem[..keep]);
            if self.taken.insert(candidate.to_lowercase()) {
                return candidate;
            }
        }
    }
}

/// The name of a magnet link with a torrent's hash, if it is one.
fn magnet_name(url: &Url) -> Option<String> {
    let hashed = url.query_pairs().any(|(k, v)| {
        k == "xt"
            && v.get(..9)
                .is_some_and(|p| p.eq_ignore_ascii_case("urn:btih:"))
    });
    hashed.then(|| {
        url.query_pairs()
            .find(|(k, _)| k == "dn")
            .and_then(|(_, v)| plain_name(&v))
            .unwrap_or_else(|| "magnet".to_string())
    })
}

/// What one link is.
enum Kind {
    File(PageFile),
    Maybe(PageFile),
}

fn classify(url: Url, how: &How, page: &Url, href: &str) -> Option<Kind> {
    let file = |url: Url, name: String, picture: bool| PageFile {
        url,
        name,
        size: None,
        picture,
    };
    if url.scheme() == "magnet" {
        let How::Anchor { .. } = how else { return None };
        let name = magnet_name(&url)?;
        return Some(Kind::File(file(url, name, false)));
    }
    if !is_web(&url) {
        return None;
    }
    let named = named_file(&url);
    let pictured = named.as_deref().is_some_and(is_picture);
    match how {
        How::Image => {
            let name = name_for(None, &url);
            Some(Kind::File(file(url, name, true)))
        }
        How::Media => {
            let name = name_for(None, &url);
            Some(Kind::File(file(url, name, pictured)))
        }
        How::Anchor { download, text } => {
            let name = name_for(download.as_deref(), &url);
            if download.is_some() || named.is_some() {
                let picture = pictured || is_picture(&name);
                return Some(Kind::File(file(url, name, picture)));
            }
            let says = |s: &str| s.to_lowercase().contains("download");
            let may = !href.trim_start().starts_with('#')
                && url != *page
                && (says(url.path()) || url.query().is_some_and(says) || says(text));
            may.then(|| Kind::Maybe(file(url, name, false)))
        }
    }
}

/// The files `html`, loaded from `base`, links to. Used also for a page a browser view
/// has already loaded.
pub fn read(base: &Url, html: &str) -> Page {
    let sink = tokenize(html);
    let resolve_on = sink
        .base
        .as_deref()
        .and_then(|h| base.join(h).ok())
        .filter(is_web)
        .unwrap_or_else(|| base.clone());
    let page_url = without_fragment(base.clone());

    let kinds: Vec<Kind> = sink
        .links
        .iter()
        .filter_map(|link| {
            let url = without_fragment(resolve_on.join(&link.href).ok()?);
            classify(url, &link.how, &page_url, &link.href)
        })
        .collect();
    // A link that is a file anywhere on the page is not also a "maybe".
    let certain: HashSet<&Url> = kinds
        .iter()
        .filter_map(|k| match k {
            Kind::File(f) => Some(&f.url),
            Kind::Maybe(_) => None,
        })
        .collect();

    let mut page = Page {
        title: sink
            .title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(MAX_TEXT)
            .collect(),
        ..Page::default()
    };
    let mut seen = HashSet::new();
    let mut names = Names::default();
    for kind in &kinds {
        match kind {
            Kind::File(f) if page.files.len() < MAX_FILES && seen.insert(&f.url) => {
                let mut f = f.clone();
                f.name = names.claim(&f.name);
                page.files.push(f);
            }
            Kind::Maybe(f)
                if page.maybe.len() < MAX_MAYBE
                    && !certain.contains(&f.url)
                    && seen.insert(&f.url) =>
            {
                page.maybe.push(f.clone());
            }
            _ => {}
        }
    }
    page
}

/// How long and how much [`look`] and [`measure`] may ask.
#[derive(Debug, Clone, Copy)]
struct Limits {
    connect: Duration,
    /// For the page itself.
    page: Duration,
    /// For one `HEAD`, redirects included.
    each: Duration,
    /// For all of them together; less than half of it when the page has files anyway.
    total: Duration,
    parallel: usize,
    count: usize,
}

const LIMITS: Limits = Limits {
    connect: Duration::from_secs(10),
    page: Duration::from_secs(15),
    each: Duration::from_secs(4),
    total: Duration::from_secs(8),
    parallel: 8,
    count: 60,
};

fn is_html(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            let essence = v.split(';').next().unwrap_or("").trim();
            essence.eq_ignore_ascii_case("text/html")
                || essence.eq_ignore_ascii_case("application/xhtml+xml")
        })
}

/// The `Content-Disposition` value, read as UTF-8 where it can be.
fn disposition(headers: &HeaderMap) -> Option<String> {
    headers
        .get(CONTENT_DISPOSITION)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
}

fn is_attachment(disposition: &str) -> bool {
    let kind = disposition.split(';').next().unwrap_or("").trim();
    kind.eq_ignore_ascii_case("attachment")
}

/// The parameters of a header such as `attachment; filename="a;b.zip"`.
fn parameters(value: &str) -> Vec<(String, String)> {
    let mut parts = vec![String::new()];
    let (mut quoted, mut escaped) = (false, false);
    for c in value.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => {
                escaped = true;
                continue;
            }
            '"' => {
                quoted = !quoted;
                continue;
            }
            ';' if !quoted => {
                parts.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(part) = parts.last_mut() {
            part.push(c);
        }
    }
    parts
        .iter()
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect()
}

/// The file name a `Content-Disposition` gives; `filename*` wins over `filename`.
fn disposition_name(value: &str) -> Option<String> {
    let parameters = parameters(value);
    let find = |name: &str| {
        parameters
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let extended = find("filename*").and_then(|v| {
        let (charset, rest) = v.split_once('\'')?;
        let (_language, encoded) = rest.split_once('\'')?;
        charset
            .eq_ignore_ascii_case("utf-8")
            .then(|| percent_decode_str(encoded).decode_utf8_lossy().into_owned())
    });
    extended
        .or_else(|| find("filename").map(str::to_string))
        .filter(|n| !n.is_empty())
}

/// Fetch `url`; if it is a page, read it and ask the servers for sizes.
pub async fn look(url: &Url, user_agent: &str) -> Result<Look, SourceError> {
    look_within(url, user_agent, LIMITS).await
}

async fn look_within(url: &Url, user_agent: &str, limits: Limits) -> Result<Look, SourceError> {
    if !is_web(url) {
        return Err(SourceError::BadAddress(
            "only http and https addresses can be looked at".to_string(),
        ));
    }
    let host = url.host_str().unwrap_or("the site").to_string();
    let failed = |e: reqwest::Error| {
        SourceError::Failed(if e.is_timeout() {
            format!("{host} did not answer in time")
        } else {
            format!("the request to {host} failed: {}", e.without_url())
        })
    };
    // The default redirect policy. A user and password in `url` become an
    // `Authorization` header, which reqwest drops when a redirect changes origin.
    let client = Client::builder()
        .user_agent(user_agent)
        .connect_timeout(limits.connect)
        .timeout(limits.page)
        .build()
        .map_err(failed)?;
    let mut response = client.get(url.clone()).send().await.map_err(failed)?;
    let status = response.status();
    let last_host = response.url().host_str().unwrap_or(&host);
    if !status.is_success() {
        let why = format!("{last_host} answered HTTP {status}");
        return Err(match status {
            StatusCode::NOT_FOUND | StatusCode::GONE => SourceError::NotFound(why),
            _ => SourceError::Failed(why),
        });
    }
    let headers = response.headers();
    if !is_html(headers) || disposition(headers).is_some_and(|d| is_attachment(&d)) {
        // Dropping the answer leaves the body unread.
        return Ok(Look::File);
    }
    let base = response.url().clone();
    let mut body = Vec::new();
    while body.len() < MAX_HTML {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let room = MAX_HTML - body.len();
                body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            }
            Ok(None) => break,
            // A page that is slow to end still has the links that did arrive.
            Err(e) if e.is_timeout() && !body.is_empty() => break,
            Err(e) => return Err(failed(e)),
        }
    }
    // Whatever charset the server names, links are nearly always ASCII, so the page is
    // read as UTF-8; only a title or a name in another charset comes out wrong.
    let page = read(&base, &String::from_utf8_lossy(&body));
    Ok(Look::Page(
        measure_within(&base, page, user_agent, &[], limits).await,
    ))
}

/// Whether an address names this machine or a network of its own, in so many words.
fn is_private(url: &Url) -> bool {
    let v4 = |ip: Ipv4Addr| {
        let [a, b, ..] = ip.octets();
        ip.is_private()
            || ip.is_loopback()
            || ip.is_link_local()
            || ip.is_broadcast()
            || a == 0
            // Shared address space of carriers and private overlays, 100.64.0.0/10.
            || (a == 100 && (64..128).contains(&b))
    };
    match url.host() {
        Some(Host::Ipv4(ip)) => v4(ip),
        Some(Host::Ipv6(ip)) => match ip.to_canonical() {
            IpAddr::V4(ip) => v4(ip),
            IpAddr::V6(ip) => {
                ip.is_loopback()
                    || ip.is_unspecified()
                    || ip.is_unique_local()
                    || ip.is_unicast_link_local()
            }
        },
        Some(Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => false,
    }
}

/// What every `HEAD` of one page needs.
struct Asker {
    client: Client,
    page: Url,
    headers: HeaderMap,
}

/// What a server said about a file.
struct Said {
    url: Url,
    headers: HeaderMap,
}

impl Asker {
    /// `HEAD`, following redirects by hand: reqwest drops only `Cookie` and
    /// `Authorization` (and the like) when a redirect changes origin, and `headers` may
    /// hold other secrets. They go to the page's own origin and nowhere else.
    async fn head(&self, mut url: Url) -> Option<Said> {
        let public = !is_private(&self.page);
        for _ in 0..=MAX_HOPS {
            if !is_web(&url) || (public && is_private(&url)) {
                return None;
            }
            let mut request = self.client.head(url.clone());
            if url.origin() == self.page.origin() {
                request = request.headers(self.headers.clone());
            }
            let response = request.send().await.ok()?;
            let status = response.status();
            if status.is_redirection() {
                let to = response.headers().get(LOCATION)?;
                url = url.join(&String::from_utf8_lossy(to.as_bytes())).ok()?;
                continue;
            }
            return status.is_success().then(|| Said {
                headers: response.headers().clone(),
                url,
            });
        }
        None
    }
}

/// Which list of a [`Page`] a file is in, and where.
#[derive(Debug, Clone, Copy)]
enum At {
    File(usize),
    Maybe(usize),
}

/// Fill in sizes, and move those of `maybe` that turn out to be files into `files`;
/// drops the rest of `maybe`. `base` is the page's own address: `headers` (such as
/// `Cookie`) are sent to its origin only. Only `HEAD` is used, since a `GET` could set
/// something off.
pub async fn measure(
    base: &Url,
    page: Page,
    user_agent: &str,
    headers: &[(String, String)],
) -> Page {
    measure_within(base, page, user_agent, headers, LIMITS).await
}

async fn measure_within(
    base: &Url,
    mut page: Page,
    user_agent: &str,
    headers: &[(String, String)],
    limits: Limits,
) -> Page {
    let headers = headers
        .iter()
        .filter_map(|(k, v)| {
            let name = HeaderName::from_bytes(k.as_bytes()).ok()?;
            let mut value = HeaderValue::from_str(v).ok()?;
            value.set_sensitive(true);
            Some((name, value))
        })
        .collect();
    let client = Client::builder()
        .user_agent(user_agent)
        .connect_timeout(limits.connect)
        .redirect(redirect::Policy::none())
        .build();
    let maybe = std::mem::take(&mut page.maybe);
    let Ok(client) = client else { return page };
    let asker = Arc::new(Asker {
        client,
        page: base.clone(),
        headers,
    });

    // The "maybe"s first: without an answer they are lost, a file only lacks its size.
    let mut waiting = maybe
        .iter()
        .enumerate()
        .map(|(i, f)| (At::Maybe(i), &f.url))
        .chain(
            page.files
                .iter()
                .enumerate()
                // The size of a `.torrent` says nothing about what it stands for.
                .filter(|(_, f)| !f.picture && !f.name.to_ascii_lowercase().ends_with(".torrent"))
                .map(|(i, f)| (At::File(i), &f.url)),
        )
        .filter(|(_, url)| is_web(url))
        .take(limits.count)
        .map(|(at, url)| (at, url.clone()));

    // With files to show, sizes and doubtful links are not worth a long wait.
    let total = if page.files.iter().any(|f| !f.picture) {
        limits.total * 3 / 8
    } else {
        limits.total
    };
    let deadline = Instant::now() + total;
    let mut asking = JoinSet::new();
    let mut answers = Vec::new();
    loop {
        while asking.len() < limits.parallel {
            let Some((at, url)) = waiting.next() else {
                break;
            };
            let asker = Arc::clone(&asker);
            let each = limits.each;
            asking.spawn(async move { (at, timeout(each, asker.head(url)).await) });
        }
        // Stops when nothing is left, or when the time for all of them is up; dropping
        // the set then abandons the rest.
        let Ok(Some(done)) = timeout_at(deadline, asking.join_next()).await else {
            break;
        };
        if let Ok((at, Ok(Some(said)))) = done {
            answers.push((at, said));
        }
    }
    drop(waiting);

    let mut found: Vec<Option<(PageFile, Said)>> = maybe.iter().map(|_| None).collect();
    for (at, said) in answers {
        let disposition = disposition(&said.headers);
        let attachment = disposition.as_deref().is_some_and(is_attachment);
        if is_html(&said.headers) && !attachment {
            continue;
        }
        let size = said
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse().ok());
        match at {
            At::File(i) => page.files[i].size = size,
            At::Maybe(i) => {
                let mut file = maybe[i].clone();
                file.size = size;
                found[i] = Some((file, said));
            }
        }
    }

    let mut names = Names::default();
    for f in &page.files {
        names.taken.insert(f.name.to_lowercase());
    }
    for (mut file, said) in found.into_iter().flatten() {
        if page.files.len() >= MAX_FILES {
            break;
        }
        // The server's name, else that of the address it sent us on to.
        let better = disposition(&said.headers)
            .as_deref()
            .and_then(disposition_name)
            .and_then(|n| plain_name(&n))
            .or_else(|| named_file(&said.url).as_deref().and_then(plain_name));
        if let Some(name) = better {
            file.name = name;
        }
        file.picture = is_picture(&file.name);
        file.name = names.claim(&file.name);
        page.files.push(file);
    }
    page
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::Mutex;

    use axum::Router;
    use axum::extract::Request;
    use axum::response::IntoResponse;

    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn page(html: &str) -> Page {
        let page = read(&url("https://example.com/dir/page.html"), html);
        all_plain(&page);
        page
    }

    fn all_plain(page: &Page) {
        for f in page.files.iter().chain(&page.maybe) {
            assert!(is_plain_name(&f.name), "{:?}", f.name);
            assert!(f.name.len() <= MAX_NAME, "{}", f.name.len());
        }
    }

    fn urls(files: &[PageFile]) -> Vec<&str> {
        files.iter().map(|f| f.url.as_str()).collect()
    }

    fn names(files: &[PageFile]) -> Vec<&str> {
        files.iter().map(|f| f.name.as_str()).collect()
    }

    #[test]
    fn links_are_resolved() {
        let p = page(
            r##"<a href="a.zip">a</a> <a href="/b.iso#part">b</a> <a href="//cdn.test/c.deb">c</a>
            <a href="../d.pdf?x=1&amp;y=2">d</a> <A HREF="  HTTP://Other.test/E.TAR.GZ ">e</A>
            <map><area href="f.7z"></map> <a href="g&#46;exe">g</a>"##,
        );
        assert_eq!(
            urls(&p.files),
            [
                "https://example.com/dir/a.zip",
                "https://example.com/b.iso",
                "https://cdn.test/c.deb",
                "https://example.com/d.pdf?x=1&y=2",
                "http://other.test/E.TAR.GZ",
                "https://example.com/dir/f.7z",
                "https://example.com/dir/g.exe",
            ]
        );
    }

    #[test]
    fn the_first_base_wins_wherever_it_stands() {
        let p = page(
            r#"<a href="a.zip">a</a><base href="https://files.test/pub/">
            <base href="https://no.test/"><a href="b.zip">b</a>"#,
        );
        assert_eq!(
            urls(&p.files),
            [
                "https://files.test/pub/a.zip",
                "https://files.test/pub/b.zip"
            ]
        );
    }

    #[test]
    fn what_counts_as_a_file() {
        for yes in [
            "a.ZIP",
            "a.torrent",
            "a.tar.zst",
            "a.tar.lzo",
            "a.iso.sha256",
            "a.gpg.asc",
            "a.json",
            "a.md",
            "a.mkv",
            "a.flac",
            "a.gguf",
            "a.bin",
            "get.php?file=setup.exe",
            "blob/main/file.zip",
        ] {
            let p = page(&format!("<a href='{yes}'>x</a>"));
            assert_eq!(p.files.len(), 1, "{yes}");
        }
        for no in [
            "a.html",
            "a.htm",
            "a.php",
            "a.aspx",
            "a.jsp",
            "a.js",
            "a.css",
            "a.woff",
            "a.ttf",
            "https://other.com",
            "https://other.org/",
            "dir/",
            "?q=1.5",
            "out?url=https://example.com.br",
            "out?to=http://sapo.pt",
            "javascript:get('a.zip')",
            "mailto:a@b.zip",
            "data:text/plain,a.zip",
            "blob:https://x/a.zip",
            "ftp://x/a.zip",
            "magnet:?xt=urn:sha1:abc",
        ] {
            let p = page(&format!("<a href=\"{no}\">x</a>"));
            assert_eq!(p, Page::default(), "{no}");
        }
    }

    #[test]
    fn scripts_styles_and_comments_are_not_markup() {
        let p = page(
            r#"<script>document.write('<a href="s.zip">x</a></scr' + 'ipt>')</script>
            <style>a::after { content: '<a href="c.zip">' }</style>
            <!-- <a href="m.zip">x</a> -->
            <textarea><a href="t.zip"></a></textarea>
            <title><a href="u.zip"></title>
            <svg><style/><title/></svg>
            <a href="real.zip">x</a>"#,
        );
        assert_eq!(names(&p.files), ["real.zip"]);
    }

    #[test]
    fn the_title_is_one_short_line() {
        let p = page("<title>\n  Big &amp;\n\t<b> small </title><title>second</title>");
        assert_eq!(p.title, "Big & <b> small");
        let p = page(&format!("<title>{}</title>", "é".repeat(5000)));
        assert_eq!(p.title, "é".repeat(MAX_TEXT));
        assert_eq!(page("no title").title, "");
    }

    #[test]
    fn the_download_attribute_names_the_file() {
        let p = page(
            r#"<a href="/get?id=7" download="Report 2026.pdf">a</a>
            <a href="/get?id=8" download>b</a> <a href="/x.html" download="">c</a>"#,
        );
        assert_eq!(names(&p.files), ["Report 2026.pdf", "get", "x.html"]);
        assert!(p.maybe.is_empty());
    }

    #[test]
    fn duplicates_go_and_equal_names_are_numbered() {
        let p = page(
            r##"<a href="a.tar.gz">1</a> <a href="a.tar.gz#x">again</a> <a href="v2/a.tar.gz">2</a>
            <a href="v3/A.tar.gz">3</a> <a href="f" download="a (2).tar.gz">4</a>
            <a href="v4/a.tar.gz">5</a>"##,
        );
        assert_eq!(
            names(&p.files),
            [
                "a.tar.gz",
                "a (2).tar.gz",
                "A (3).tar.gz",
                "a (2) (2).tar.gz",
                "a (4).tar.gz"
            ]
        );
    }

    #[test]
    fn pictures_are_flagged() {
        let p = page(
            r#"<a href="big.JPG"><img src="thumb.png"></a> <img src="/render?id=3">
            <video src="v.mp4"><source src="w.webm"><track src="s.vtt"></video>
            <audio src="/stream/9"></audio> <img src="data:image/png;base64,AA"> <img src="">"#,
        );
        let got: Vec<_> = p
            .files
            .iter()
            .map(|f| (f.name.as_str(), f.picture))
            .collect();
        assert_eq!(
            got,
            [
                ("big.JPG", true),
                ("thumb.png", true),
                ("render", true),
                ("v.mp4", false),
                ("w.webm", false),
                ("s.vtt", false),
                ("9", false),
            ]
        );
    }

    #[test]
    fn magnets() {
        let p = page(
            r#"<a href="magnet:?xt=urn:btih:ABC&dn=Some+Thing%3A+1&tr=x">a</a>
            <a href="magnet:?xt=urn:btih:def">b</a>"#,
        );
        assert_eq!(names(&p.files), ["Some Thing_ 1", "magnet"]);
    }

    #[test]
    fn links_that_may_be_files() {
        let p = read(
            &url("https://example.com/download/"),
            r##"<a href="latest">a</a> <a href="/get?action=DownLoad">b</a>
            <a href="/r/1"><span>Down</span>load now</a> <a href="/r/2">other</a> download
            <a href="#download">anchor</a> <a href="">self</a> <a href="/download/#top">self</a>
            <a href="/x">Download</a> <a href="/x" download>x</a>"##,
        );
        assert_eq!(
            urls(&p.maybe),
            [
                "https://example.com/download/latest",
                "https://example.com/get?action=DownLoad",
                "https://example.com/r/1",
            ]
        );
        assert_eq!(names(&p.files), ["x"]);
        let many: String = (0..50)
            .map(|i| format!("<a href='download/{i}'>x</a>"))
            .collect();
        assert_eq!(page(&many).maybe.len(), MAX_MAYBE);
        // An anchor is one even when `base` would send it elsewhere.
        let p = page("<base href='https://cdn.test/'><a href='#download'>x</a>");
        assert!(p.maybe.is_empty());
    }

    #[test]
    fn names_are_safe() {
        for (href, name) in [
            ("%2e%2e%2F%2e%2e%2Fetc%2Fpasswd.zip", "_.._etc_passwd.zip"),
            ("a%5Cb%00c.zip", "a_b_c.zip"),
            ("CON.zip", "_CON.zip"),
            ("lpt1%20.tar.gz", "_lpt1 .tar.gz"),
            (".hidden.zip", "hidden.zip"),
            ("caf%C3%A9%20%282%29.zip", "café (2).zip"),
            ("evil%E2%80%AEpiz.exe", "evil_piz.exe"),
            ("get?f=..%2F..%2Fx.zip", "x.zip"),
        ] {
            let p = page(&format!("<a href='{href}'>x</a>"));
            assert_eq!(names(&p.files), [name], "{href}");
        }
        for download in ["../../x", "nul", "a. . .", "...", " ", "a:b?c"] {
            let p = page(&format!("<a href='/' download='{download}'>x</a>"));
            assert_eq!(p.files.len(), 1, "{download}");
        }
        let p = page("<a href='/' download='..'>x</a>");
        assert_eq!(names(&p.files), ["example.com"]);
        let long = "é".repeat(400);
        let p = page(&format!(
            "<a href='{long}.zip'>x</a><a href='2/{long}.zip'>y</a>"
        ));
        assert!(p.files.iter().all(|f| f.name.ends_with(".zip")));
        assert!(p.files[1].name.ends_with(" (2).zip"));
    }

    #[test]
    fn broken_html_does_not_panic() {
        for html in [
            "",
            "<",
            "<a",
            "<a href=",
            "<a href='x.zip",
            "</a></title><<<>>>",
            "<!--",
            "<script><!--<script>",
            "&#x110000;&#0;\0<a href='\0.zip'>\0</a>",
            "<a href='http://[bad/a.zip'>x</a><base href='http://[bad'>",
            "<base href='mailto:a@b'><a href='a.zip'>",
            "<plaintext><a href='a.zip'>",
        ] {
            page(html);
        }
        assert_eq!(page("<a href='a.zip'>unclosed").files.len(), 1);
    }

    #[test]
    fn there_is_a_most() {
        let many: String = (0..MAX_FILES + 100)
            .map(|i| format!("<a href='{i}/a.zip'>x</a>"))
            .collect();
        assert_eq!(page(&many).files.len(), MAX_FILES);
    }

    #[test]
    fn disposition_names() {
        for (value, name) in [
            (r#"attachment; filename="a;b \"c\".zip""#, r#"a;b "c".zip"#),
            ("attachment; filename=plain.zip", "plain.zip"),
            (
                "attachment; filename=x; filename*=UTF-8''na%C3%AFve.zip",
                "naïve.zip",
            ),
        ] {
            assert_eq!(disposition_name(value).as_deref(), Some(name), "{value}");
        }
        assert_eq!(disposition_name("attachment"), None);
    }

    #[test]
    fn private_addresses() {
        for yes in [
            "http://localhost/",
            "http://a.localhost./",
            "http://127.1/",
            "http://2130706433/",
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/",
            "http://100.100.0.1/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:10.0.0.1]/",
        ] {
            assert!(is_private(&url(yes)), "{yes}");
        }
        for no in [
            "https://example.com/",
            "http://8.8.8.8/",
            "http://[2001:db8::1]/",
        ] {
            assert!(!is_private(&url(no)), "{no}");
        }
    }

    const QUICK: Limits = Limits {
        connect: Duration::from_secs(2),
        page: Duration::from_secs(3),
        each: Duration::from_millis(1500),
        total: Duration::from_secs(3),
        parallel: 8,
        count: 60,
    };

    /// What a test server was asked: method, path and headers.
    type Log = Arc<Mutex<Vec<(String, String, HeaderMap)>>>;
    type Reply = (u16, Vec<(&'static str, String)>, String);

    /// A server answering with `reply(path)`; paths with `slow` in them hang.
    async fn serve(reply: impl Fn(&str) -> Reply + Send + Sync + 'static) -> (Url, Log) {
        let log = Log::default();
        let seen = Arc::clone(&log);
        let reply = Arc::new(reply);
        let app = Router::new().fallback(move |request: Request| {
            let (seen, reply) = (Arc::clone(&seen), Arc::clone(&reply));
            async move {
                let path = request.uri().path().to_string();
                seen.lock().expect("log").push((
                    request.method().to_string(),
                    path.clone(),
                    request.headers().clone(),
                ));
                if path.contains("slow") {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
                let (status, headers, body) = reply(&path);
                let mut response = body.into_response();
                *response.status_mut() = StatusCode::from_u16(status).expect("status");
                response.headers_mut().remove(CONTENT_TYPE);
                for (name, value) in headers {
                    response.headers_mut().insert(
                        HeaderName::from_static(name),
                        HeaderValue::from_str(&value).expect("value"),
                    );
                }
                response
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base = url(&format!("http://{}/", listener.local_addr().expect("addr")));
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        (base, log)
    }

    fn typed(kind: &str, body: &str) -> Reply {
        (200, vec![("content-type", kind.to_string())], body.into())
    }

    async fn looked(base: &Url) -> Page {
        match look_within(base, "test-agent", QUICK).await.expect("look") {
            Look::Page(page) => {
                all_plain(&page);
                page
            }
            Look::File => panic!("a file"),
        }
    }

    #[tokio::test]
    async fn a_page_is_read_and_measured() {
        let (base, log) = serve(|path| match path {
            "/" => (302, vec![("location", "/dir/page".into())], String::new()),
            "/dir/page" => typed(
                "Text/HTML; charset=iso-8859-1",
                r#"<title>T</title><img src="/p.png"><a href="a.zip">a</a>
                <a href="magnet:?xt=urn:btih:1">m</a> <a href="gone.zip">g</a>
                <a href="page.zip">html</a>
                <a href="/download/named">n</a> <a href="/download/moved">m</a>
                <a href="/download/page">p</a> <a href="/download/gone">g</a>
                <a href="/download/attached">h</a>"#,
            ),
            "/dir/a.zip" => typed("application/zip", "12345"),
            "/dir/gone.zip" | "/download/gone" => (404, vec![], "no".into()),
            "/dir/page.zip" | "/download/page" => typed("text/html", "<p>"),
            "/download/named" => (
                200,
                vec![
                    ("content-type", "application/zip".into()),
                    (
                        "content-disposition",
                        "attachment; filename=../a.zip".into(),
                    ),
                ],
                "123".into(),
            ),
            "/download/moved" => (301, vec![("location", "/f/b.iso".into())], String::new()),
            "/f/b.iso" => typed("application/octet-stream", "1234567"),
            "/download/attached" => (
                200,
                vec![
                    ("content-type", "text/html".into()),
                    ("content-disposition", "attachment".into()),
                ],
                "12".into(),
            ),
            _ => (500, vec![], String::new()),
        })
        .await;
        let page = looked(&base).await;
        assert_eq!(page.title, "T");
        assert!(page.maybe.is_empty());
        let got: Vec<_> = page
            .files
            .iter()
            .map(|f| (f.name.as_str(), f.size))
            .collect();
        assert_eq!(
            got,
            [
                ("p.png", None),
                ("a.zip", Some(5)),
                ("magnet", None),
                ("gone.zip", None),
                ("page.zip", None),
                // `filename=../a.zip`, made plain.
                ("_a.zip", Some(3)),
                ("b.iso", Some(7)),
                ("attached", Some(2)),
            ]
        );
        for (method, path, headers) in log.lock().expect("log").iter() {
            let want = if path == "/" || path == "/dir/page" {
                "GET"
            } else {
                "HEAD"
            };
            assert_eq!(method, want, "{path}");
            assert_ne!(path, "/p.png");
            assert_eq!(headers["user-agent"], "test-agent");
        }
    }

    #[tokio::test]
    async fn a_promoted_name_is_numbered() {
        let (base, _) = serve(|_| {
            (
                200,
                vec![("content-disposition", "attachment; filename=a.zip".into())],
                String::new(),
            )
        })
        .await;
        let read = read(&base, "<a href='a.zip'>a</a><a href='download'>d</a>");
        let page = measure(&base, read, "t", &[]).await;
        assert_eq!(names(&page.files), ["a.zip", "a (2).zip"]);
    }

    #[tokio::test]
    async fn headers_stay_with_the_page_s_own_origin() {
        let (other, others) = serve(|_| typed("application/zip", "1")).await;
        let away = other.join("moved.zip").expect("url").to_string();
        let (base, own) = serve(move |path| match path {
            "/away.zip" => (302, vec![("location", away.clone())], String::new()),
            _ => typed("application/zip", "1"),
        })
        .await;
        let html = format!(
            "<a href='own.zip'>a</a><a href='away.zip'>b</a><a href='{other}direct.zip'>c</a>"
        );
        let secret = [
            ("Cookie".to_string(), "session=1".to_string()),
            ("X-Token".to_string(), "secret".to_string()),
            ("bad name".to_string(), "x".to_string()),
        ];
        let page = measure(&base, read(&base, &html), "t", &secret).await;
        assert!(page.files.iter().all(|f| f.size == Some(1)));
        let own = own.lock().expect("log");
        assert_eq!(own.len(), 2);
        assert!(own.iter().all(|(_, _, h)| h["x-token"] == "secret"));
        assert!(own.iter().all(|(_, _, h)| h["cookie"] == "session=1"));
        let others = others.lock().expect("log");
        assert_eq!(others.len(), 2);
        for (_, path, h) in others.iter() {
            assert!(h.get("cookie").is_none(), "{path}");
            assert!(h.get("x-token").is_none(), "{path}");
        }
    }

    #[tokio::test]
    async fn a_password_in_the_address_does_not_travel() {
        let (other, others) = serve(|_| typed("text/html", "<a href='x.zip'>x</a>")).await;
        let to = other.to_string();
        let (mut base, own) =
            serve(move |_| (302, vec![("location", to.clone())], "".into())).await;
        base.set_username("me").expect("user");
        base.set_password(Some("secret")).expect("password");
        let page = looked(&base).await;
        assert!(own.lock().expect("log")[0].2.get("authorization").is_some());
        for (_, path, h) in others.lock().expect("log").iter() {
            assert!(h.get("authorization").is_none(), "{path}");
            assert!(!format!("{h:?}").contains("secret"), "{path}");
        }
        assert_eq!(page.files[0].url.password(), None);
    }

    #[tokio::test]
    async fn a_public_page_cannot_reach_into_this_network() {
        let (local, log) = serve(|_| typed("application/zip", "1")).await;
        let public = url("https://example.invalid/");
        let html = format!("<a href='{local}a.zip'>a</a><a href='{local}download'>b</a>");
        let page = measure(&public, read(&public, &html), "t", &[]).await;
        assert_eq!(names(&page.files), ["a.zip"]);
        assert_eq!(page.files[0].size, None);
        assert!(log.lock().expect("log").is_empty());
    }

    #[tokio::test]
    async fn slow_answers_do_not_hold_up_the_rest() {
        let (base, _) = serve(|_| typed("application/zip", "1234")).await;
        let mut html = String::from("<a href='slow-download'>m</a>");
        for i in 0..5 {
            html += &format!("<a href='slow{i}.zip'>s</a><a href='fast{i}.zip'>f</a>");
        }
        // Each is stopped by its own limit, then all by the common one.
        for (each, total) in [(200, 5000), (20_000, 800)] {
            let limits = Limits {
                each: Duration::from_millis(each),
                total: Duration::from_millis(total),
                ..QUICK
            };
            let started = Instant::now();
            let page = measure_within(&base, read(&base, &html), "t", &[], limits).await;
            assert!(started.elapsed() < Duration::from_millis(2500));
            assert!(page.maybe.is_empty());
            assert_eq!(page.files.len(), 10);
            for f in &page.files {
                let fast = f.name.starts_with("fast");
                // Behind six hanging requests in eight places all the fast ones get by.
                assert_eq!(f.size, fast.then_some(4), "{}", f.name);
            }
        }
    }

    #[tokio::test]
    async fn only_so_many_are_asked_about() {
        let (base, log) = serve(|_| typed("application/zip", "1")).await;
        let html: String = (0..70)
            .map(|i| format!("<a href='{i}.zip'>x</a>"))
            .collect();
        let page = measure(&base, read(&base, &html), "t", &[]).await;
        assert_eq!(page.files.iter().filter(|f| f.size.is_some()).count(), 60);
        assert_eq!(log.lock().expect("log").len(), 60);
    }

    /// A server that sends `head` and never the body it promises.
    fn hanging(head: &'static str) -> Url {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = url(&format!("http://{}/", listener.local_addr().expect("addr")));
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0; 4096];
            let _ = stream.read(&mut request);
            stream.write_all(head.as_bytes()).expect("write");
            std::thread::sleep(Duration::from_secs(30));
        });
        base
    }

    #[tokio::test]
    async fn a_file_is_known_without_its_body() {
        for head in [
            "HTTP/1.1 200 OK\r\ncontent-type: application/zip\r\ncontent-length: 99\r\n\r\n",
            "HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\n",
            "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\n\
             content-disposition: attachment; filename=a.html\r\ncontent-length: 99\r\n\r\n",
        ] {
            let base = hanging(head);
            let started = Instant::now();
            let got = look_within(&base, "t", QUICK).await.expect("look");
            assert_eq!(got, Look::File);
            assert!(started.elapsed() < Duration::from_secs(2));
        }
    }

    #[tokio::test]
    async fn a_page_that_does_not_end_is_read_as_far_as_it_came() {
        let base = hanging(
            "HTTP/1.1 200 OK\r\ncontent-type: application/xhtml+xml\r\n\
             content-length: 999\r\n\r\n<a href='magnet:?xt=urn:btih:1'>m</a>",
        );
        let limits = Limits {
            page: Duration::from_millis(500),
            ..QUICK
        };
        let got = look_within(&base, "t", limits).await.expect("look");
        let Look::Page(page) = got else {
            panic!("a file")
        };
        assert_eq!(page.files.len(), 1);
    }

    #[tokio::test]
    async fn only_so_much_of_a_page_is_read() {
        let (base, _) = serve(|_| {
            let filler = " ".repeat(MAX_HTML);
            typed(
                "text/html",
                &format!("<a href='magnet:?xt=urn:btih:1'>a</a>{filler}<a href='b.zip'>b</a>"),
            )
        })
        .await;
        assert_eq!(names(&looked(&base).await.files), ["magnet"]);
    }

    #[tokio::test]
    async fn errors_are_plain() {
        let (base, _) = serve(|path| match path {
            "/gone" => (404, vec![], String::new()),
            _ => (503, vec![], String::new()),
        })
        .await;
        let gone = look(&base.join("gone").expect("url"), "t").await;
        assert!(
            matches!(&gone, Err(SourceError::NotFound(m)) if m == "127.0.0.1 answered HTTP 404 Not Found"),
            "{gone:?}"
        );
        let down = look(&base, "t").await;
        assert!(
            matches!(&down, Err(SourceError::Failed(m)) if m.contains("503")),
            "{down:?}"
        );
        let other = look(&url("ftp://x/"), "t").await;
        assert!(
            matches!(other, Err(SourceError::BadAddress(_))),
            "{other:?}"
        );
    }

    #[test]
    fn the_futures_can_cross_threads() {
        fn send<T: Send>(_: T) {}
        let u = url("https://x/");
        send(look(&u, "t"));
        send(measure(&u, Page::default(), "t", &[]));
    }
}
