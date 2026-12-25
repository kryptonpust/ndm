//! The files a web page links to, in the add sheet: found by `ndm_sources::page`, shown as a
//! list to tick, and turned into one download each.

use ndm_sources::page::{Page, PageFile};
use ndm_types::{Cookies, JobRequest, Source};
use ndm_view::{FileKind, PickFile, Picker};
use url::Url;

use crate::records::{Pick, PickLine};
use crate::video::Video;

/// Sent when a page is read here; the page view has its own.
pub(crate) const USER_AGENT: &str = concat!(
    "Mozilla/5.0 (Linux; Android 10; K) NDM/",
    env!("CARGO_PKG_VERSION")
);
const MAX_TORRENT: usize = 16 << 20;

/// What a site needs to give a file out, as the page view had it.
#[derive(Clone, Default)]
pub(crate) struct Web {
    /// For the origin of the address they came with, and no other.
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    pub referer: Option<String>,
}

impl Web {
    pub fn headers(&self) -> Vec<(String, String)> {
        // A line break would start a header of its own.
        let ok = |v: &&String| !v.is_empty() && !v.chars().any(char::is_control);
        [("Referer", &self.referer), ("User-Agent", &self.user_agent)]
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_owned(), v.as_ref().filter(ok)?.clone())))
            .collect()
    }

    /// What came with a download that was tapped on the page `from`. The cookies are those
    /// for `url` already.
    pub fn caught(
        url: &str,
        cookies: Option<String>,
        user_agent: Option<String>,
        from: Option<&str>,
    ) -> Self {
        let referer = match (Url::parse(url), from.map(Url::parse)) {
            (Ok(file), Some(Ok(page))) => Self::default().for_file(&page, &file).referer,
            _ => None,
        };
        Self {
            cookies,
            user_agent,
            referer,
        }
    }

    /// Put it on a download.
    pub fn apply(&self, req: &mut JobRequest) {
        req.headers.extend(self.headers());
        if let Some(c) = &self.cookies {
            req.cookies = Cookies::from_header(c);
        }
    }

    /// The same for `file`, found on `page`: the login stays with the page's own origin, and
    /// another site learns only the page's origin, as from a browser.
    fn for_file(&self, page: &Url, file: &Url) -> Self {
        let own = page.origin() == file.origin();
        let downgrade = page.scheme() == "https" && file.scheme() == "http";
        let referer = if downgrade {
            None
        } else if own {
            let mut p = page.clone();
            p.set_fragment(None);
            let _ = p.set_username("");
            let _ = p.set_password(None);
            Some(p.into())
        } else {
            Some(format!("{}/", page.origin().ascii_serialization()))
        };
        Self {
            cookies: self.cookies.clone().filter(|_| own),
            user_agent: self.user_agent.clone(),
            referer,
        }
    }
}

/// Where looking at the link stands.
#[derive(Default)]
pub(crate) enum Look {
    /// Not looked at.
    #[default]
    None,
    /// At a video, or else at a page.
    Looking(bool),
    /// It is a file, or nobody is to look.
    File,
    /// Why the page could not be read, in words.
    Failed(String),
    Page(Box<Shown>),
    /// A video sent in pieces.
    Video(Box<Video>),
    /// Why it cannot be taken, in words.
    NoVideo(String),
}

/// A page that was read.
pub(crate) struct Shown {
    base: Url,
    page: Page,
    web: Web,
    pictures: bool,
}

fn is_torrent(f: &PageFile) -> bool {
    f.url.scheme() == "magnet" || f.name.to_ascii_lowercase().ends_with(".torrent")
}

fn group(f: &PageFile) -> &'static str {
    if is_torrent(f) {
        return "page-group-torrents";
    }
    match FileKind::of(&f.name) {
        _ if f.picture => "page-group-images",
        FileKind::Image => "page-group-images",
        FileKind::App => "page-group-apps",
        FileKind::Disc => "page-group-discs",
        FileKind::Archive => "page-group-archives",
        FileKind::Document => "page-group-documents",
        FileKind::Video => "page-group-video",
        FileKind::Audio => "page-group-audio",
        FileKind::Model => "page-group-models",
        FileKind::Folder | FileKind::Other => "page-group-other",
    }
}

impl Shown {
    pub fn new(base: Url, page: Page, web: Web) -> Self {
        Self {
            base,
            page,
            web,
            pictures: false,
        }
    }

    pub fn title(&self) -> String {
        if self.page.title.is_empty() {
            self.base.host_str().unwrap_or_default().to_owned()
        } else {
            self.page.title.clone()
        }
    }

    /// Pictures that are left out of the list.
    pub fn hidden_pictures(&self) -> usize {
        if self.pictures {
            return 0;
        }
        self.page.files.iter().filter(|f| f.picture).count()
    }

    pub fn show_pictures(&mut self) {
        self.pictures = true;
    }

    fn listed(&self) -> impl Iterator<Item = (u32, &PageFile)> {
        (0..)
            .zip(&self.page.files)
            .filter(|(_, f)| self.pictures || !f.picture)
    }

    pub fn is_empty(&self) -> bool {
        self.listed().next().is_none()
    }

    /// The list to tick. `old` keeps its ticks. Nothing is ticked for the person, unless
    /// there is only one file.
    pub fn files(&self, old: Option<&Picker>) -> Vec<PickFile> {
        let s = crate::shared_strings();
        let mut groups: Vec<_> = self.listed().map(|(_, f)| group(f)).collect();
        let only = groups.len() == 1;
        groups.sort_unstable();
        groups.dedup();
        let old = old.map(Picker::selection).unwrap_or_default();
        self.listed()
            .map(|(index, f)| PickFile {
                index,
                path: if groups.len() > 1 {
                    format!("{}/{}", s.t(group(f)), f.name)
                } else {
                    f.name.clone()
                },
                size: f.size.unwrap_or(0),
                selected: only || old.contains(&index),
                first: false,
                there: false,
            })
            .collect()
    }

    /// Say what a page does not tell, where a torrent's list has a size for every file.
    pub fn words(&self, picker: &Picker, pick: &mut Pick) {
        let s = crate::shared_strings();
        let size = |i: u32| self.page.files.get(i as usize).and_then(|f| f.size);
        for row in &mut pick.rows {
            match row {
                PickLine::File {
                    index, size: text, ..
                } => {
                    let f = self.page.files.get(*index as usize);
                    if f.is_some_and(is_torrent) {
                        // Its size is that of the small file, not of what it stands for.
                        text.clear();
                    } else if f.is_some_and(|f| f.size.is_none()) {
                        *text = s.t("page-size-unknown");
                    }
                }
                PickLine::Folder { summary, .. } => summary.clear(),
            }
        }
        let chosen = picker.selection();
        pick.summary = s.f(
            "page-summary",
            &[
                ("selected", chosen.len().into()),
                ("total", picker.files().len().into()),
            ],
        );
        let known: Option<u64> = chosen
            .iter()
            .map(|&i| {
                let small = self.page.files.get(i as usize).is_some_and(is_torrent);
                size(i).filter(|_| !small)
            })
            .sum();
        if let Some(n) = known.filter(|&n| n > 0) {
            pick.summary.push_str(" · ");
            pick.summary.push_str(&ndm_view::format::size(n));
        }
        pick.web = true;
    }

    /// The ticked files, each with what its site needs.
    pub fn chosen(&self, picker: &Picker) -> Vec<Item> {
        picker
            .selection()
            .into_iter()
            .filter_map(|i| self.page.files.get(i as usize))
            .map(|f| Item {
                torrent: is_torrent(f),
                url: f.url.clone(),
                web: if f.url.scheme() == "magnet" {
                    Web::default()
                } else {
                    self.web.for_file(&self.base, &f.url)
                },
            })
            .collect()
    }
}

/// One file to download from a page.
pub(crate) struct Item {
    pub url: Url,
    pub web: Web,
    torrent: bool,
}

impl Item {
    /// What to download: for a link to a `.torrent`, what is in it.
    pub async fn source(&mut self) -> Result<Source, String> {
        let words = |e: ndm_types::TypesError| e.to_string();
        if self.url.scheme() == "magnet" {
            return Source::magnet(self.url.as_str()).map_err(words);
        }
        if !self.torrent {
            return Source::http(self.url.as_str()).map_err(words);
        }
        let web = std::mem::take(&mut self.web);
        let mut headers = web.headers();
        if let Some(c) = &web.cookies {
            headers.push(("Cookie".to_owned(), c.clone()));
        }
        let agent = web.user_agent.as_deref().unwrap_or(USER_AGENT);
        let bytes = ndm_sources::fetch(&self.url, agent, &headers, MAX_TORRENT)
            .await
            .map_err(|e| e.to_string())?;
        Source::torrent_file(&bytes).map_err(words)
    }
}

/// Is it worth asking whether `url` is a page? Not when its name is that of a file.
pub(crate) fn may_be_page(url: &str) -> bool {
    let Ok(u) = Url::parse(url) else { return false };
    if !matches!(u.scheme(), "http" | "https") {
        return false;
    }
    let name = u.path().rsplit('/').next().unwrap_or_default();
    let Some((_, ext)) = name.rsplit_once('.') else {
        return true;
    };
    let ext = ext.to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" | "xhtml" | "m3u8" | "mpd" => true,
        "torrent" | "bin" => false,
        _ => FileKind::of(name) == FileKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn file(u: &str, size: Option<u64>, picture: bool) -> PageFile {
        PageFile {
            url: url(u),
            name: u.rsplit('/').next().unwrap_or_default().to_owned(),
            size,
            picture,
        }
    }

    fn shown() -> Shown {
        let page = Page {
            title: "Files".into(),
            files: vec![
                file("https://a.org/x.iso", Some(5_000_000_000), false),
                file("https://b.org/y.zip", None, false),
                file("https://a.org/logo.png", Some(10), true),
                file("https://a.org/x.iso.torrent", Some(400), false),
            ],
            maybe: vec![],
        };
        let web = Web {
            cookies: Some("id=1; t=2".into()),
            user_agent: Some("UA".into()),
            referer: None,
        };
        Shown::new(url("https://me:pw@a.org/get?q=1#top"), page, web)
    }

    #[test]
    fn a_login_goes_only_to_the_page_s_own_origin() {
        let s = shown();
        let mut p = Picker::new(s.files(None));
        p.set_shown(true);
        let items = s.chosen(&p);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].web.cookies.as_deref(), Some("id=1; t=2"));
        assert_eq!(
            items[0].web.referer.as_deref(),
            Some("https://a.org/get?q=1")
        );
        assert_eq!(items[1].web.cookies, None);
        assert_eq!(items[1].web.referer.as_deref(), Some("https://a.org/"));
        // Neither the login nor the page is told over an unprotected connection.
        let plain = s.web.for_file(&s.base, &url("http://a.org/x.iso"));
        assert_eq!((plain.cookies, plain.referer), (None, None));
        for port in ["https://a.org:8443/x", "https://sub.a.org/x"] {
            assert_eq!(s.web.for_file(&s.base, &url(port)).cookies, None, "{port}");
        }
    }

    #[test]
    fn another_site_learns_only_where_the_person_came_from() {
        let from = |url: &str| {
            Web::caught(
                url,
                Some("a=1".into()),
                None,
                Some("https://a.org/my/page?x=1"),
            )
            .referer
        };
        assert_eq!(
            from("https://a.org/f").as_deref(),
            Some("https://a.org/my/page?x=1")
        );
        assert_eq!(
            from("https://cdn.b.org/f").as_deref(),
            Some("https://a.org/")
        );
        assert_eq!(from("http://a.org/f"), None);
        assert_eq!(
            from("magnet:?xt=urn:btih:1").as_deref(),
            Some("https://a.org/")
        );
    }

    #[test]
    fn headers_cannot_be_smuggled_in() {
        let w = Web {
            cookies: None,
            user_agent: Some("UA\r\nX-Evil: 1".into()),
            referer: Some("https://a.org/".into()),
        };
        assert_eq!(
            w.headers(),
            [("Referer".to_owned(), "https://a.org/".to_owned())]
        );
    }

    #[test]
    fn pictures_wait_to_be_asked_for_and_ticks_stay() {
        let mut s = shown();
        assert_eq!(s.hidden_pictures(), 1);
        let mut p = Picker::new(s.files(None));
        assert_eq!((p.files().len(), p.selection().len()), (3, 0));
        p.click(1, false);
        s.show_pictures();
        let p = Picker::new(s.files(Some(&p)));
        assert_eq!((p.files().len(), p.selection()), (4, vec![1]));
        assert_eq!(s.hidden_pictures(), 0);
    }

    #[test]
    fn the_words_do_not_claim_sizes_nobody_knows() {
        let s = shown();
        let mut p = Picker::new(s.files(None));
        let words = |p: &Picker| {
            let mut pick = crate::records::pick(p, crate::shared_strings(), true, String::new());
            s.words(p, &mut pick);
            pick
        };
        p.click(0, false);
        assert_eq!(words(&p).summary, "1 of 3 files selected · 5.0 GB");
        p.click(1, false);
        let pick = words(&p);
        assert_eq!(pick.summary, "2 of 3 files selected");
        let sizes: Vec<_> = pick
            .rows
            .iter()
            .filter_map(|r| match r {
                PickLine::File { name, size, .. } => Some((name.as_str(), size.as_str())),
                PickLine::Folder { .. } => None,
            })
            .collect();
        assert!(sizes.contains(&("y.zip", "Size unknown")), "{sizes:?}");
        assert!(sizes.contains(&("x.iso.torrent", "")), "{sizes:?}");
    }

    #[test]
    fn links_worth_a_look() {
        for yes in [
            "https://ubuntu.com/download/alternative-downloads",
            "https://x.org",
            "https://x.org/get.php?id=3",
            "http://x.org/index.html",
            "https://x.org/v1.2",
        ] {
            assert!(may_be_page(yes), "{yes}");
        }
        for no in [
            "https://x.org/a.iso",
            "https://x.org/a.torrent",
            "https://x.org/a.mp4?t=1",
            "magnet:?xt=urn:btih:1",
            "x.org",
        ] {
            assert!(!may_be_page(no), "{no}");
        }
    }
}
