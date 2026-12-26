//! Add-download form logic (DesktopAdd mockup): what is typed, what is valid,
//! the words under the fields, and what to send.

use crate::picker::{PickFile, Picker};
use crate::row::{Run, Tone};
use crate::schedule::{Schedule, ScheduleRequest};
use crate::strings::Strings;
use crate::text;
use crate::video::{self, Video};
use ndm_types::HlsInfo;

/// Why a link was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    /// Nothing typed.
    Empty,
    /// Not something that can be a web address.
    Invalid,
    /// A scheme NDM cannot download (ftp, ...).
    UnsupportedScheme,
    /// A magnet link for a BitTorrent v2-only torrent (`urn:btmh:` and no `urn:btih:`).
    V2Only,
}

/// A link that can be downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedLink {
    /// The address with its scheme (`https://` is added to a bare host).
    pub url: String,
    /// The host.
    pub host: String,
    /// The file name the link suggests, if any.
    pub file_name: Option<String>,
    /// A magnet link (a torrent), not a web address.
    pub magnet: bool,
}

fn valid_host(h: &str) -> bool {
    !h.is_empty()
        && h.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '.' | '_' | ':'))
        && !h.starts_with(['.', '-'])
}

/// Parse what was typed or pasted into a link.
pub fn parse_link(input: &str) -> Result<ParsedLink, LinkError> {
    let t = input.trim();
    if t.is_empty() {
        return Err(LinkError::Empty);
    }
    if t.contains(char::is_whitespace) {
        return Err(LinkError::Invalid);
    }
    if t.to_ascii_lowercase().starts_with("magnet:?") {
        // `magnet:?xt=urn:btih:<hash>`: 40 hex digits or 32 base32 characters.
        let has_hash = t.split(['?', '&']).any(|p| {
            p.to_ascii_lowercase()
                .strip_prefix("xt=urn:btih:")
                .is_some_and(|h| {
                    (h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()))
                        || (h.len() == 32 && h.bytes().all(|b| b.is_ascii_alphanumeric()))
                })
        });
        if !has_hash {
            let lower = t.to_ascii_lowercase();
            return Err(if lower.contains("xt=urn:btmh:") {
                LinkError::V2Only
            } else {
                LinkError::Invalid
            });
        }
        return Ok(ParsedLink {
            url: t.to_owned(),
            host: String::new(),
            file_name: text::magnet_name(t),
            magnet: true,
        });
    }
    let url = match t.split_once("://") {
        Some((scheme, _)) => {
            let s = scheme.to_ascii_lowercase();
            if s == "http" || s == "https" {
                t.to_owned()
            } else if !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
            {
                return Err(LinkError::UnsupportedScheme);
            } else {
                return Err(LinkError::Invalid);
            }
        }
        None => {
            if t.to_ascii_lowercase().starts_with("magnet:") {
                return Err(LinkError::Invalid);
            }
            // "huggingface.co/meta-llama/x": a bare host with a dot is taken as https.
            let host_part = t.split(['/', '?', '#']).next().unwrap_or("");
            if host_part.contains('.') && valid_host(host_part.rsplit('@').next().unwrap_or("")) {
                format!("https://{t}")
            } else {
                return Err(LinkError::Invalid);
            }
        }
    };
    let host = text::host(&url).ok_or(LinkError::Invalid)?;
    if !valid_host(&host) && !host.contains(':') {
        return Err(LinkError::Invalid);
    }
    Ok(ParsedLink {
        file_name: text::file_name(&url),
        url,
        host,
        magnet: false,
    })
}

/// A link worth pre-filling from the clipboard: one line holding a full http(s) address or a magnet link.
pub fn clipboard_link(clip: &str) -> Option<String> {
    let t = clip.trim();
    if t.len() > 2048 || t.contains(char::is_whitespace) {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    if !(lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("magnet:?"))
    {
        return None;
    }
    parse_link(t).ok().map(|p| p.url)
}

/// Is `path` an absolute folder path (Unix, drive letter or UNC)?
fn is_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with('/')
        || path.starts_with("\\\\")
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'\\' || b[2] == b'/'))
}

/// What a submit sends to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddRequest {
    /// The link, with scheme (a `magnet:` link for a torrent). Empty when a
    /// `.torrent` file was chosen: see `torrent_file`.
    pub url: String,
    /// The folder, absolute.
    pub folder: String,
    /// The `.torrent` file the person chose.
    pub torrent_file: Option<String>,
    /// The files to download, when the person looked at the list and left some out.
    pub select: Option<Vec<u32>>,
    /// Of those, the ones to download before the rest.
    pub first: Vec<u32>,
    /// Fetch it from the front, to be played while the rest arrives.
    pub play_early: bool,
    /// When it starts and what it waits for.
    pub schedule: ScheduleRequest,
    /// The link is a video in pieces: what was chosen of it.
    pub video: Option<VideoChoice>,
}

/// The chosen quality of a video in pieces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoChoice {
    /// The largest picture height wanted (`None`: the best).
    pub height: Option<u32>,
    /// What to call the file, without its ending.
    pub name: Option<String>,
}

/// A link to a video in pieces: what asking its site for the qualities brought.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum VideoLook {
    /// Not asked.
    #[default]
    None,
    /// Asked; `slow` once the answer takes long.
    Asking {
        /// Say so.
        slow: bool,
    },
    /// The qualities to choose from.
    Ready(Box<Video>),
    /// It cannot be added, and why.
    Refused(String),
}

/// The file list of the torrent being added.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Preview {
    /// Not asked for.
    #[default]
    None,
    /// Waiting for the daemon (a magnet link needs the swarm: this can take a while).
    Loading,
    /// The list, with the person's choices.
    Ready {
        /// Torrent name.
        name: String,
        /// Its files and which are ticked.
        files: Picker,
    },
    /// The daemon could not read it; the text is in words.
    Failed(String),
}

/// Where the form is in its life.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FormStatus {
    /// Being edited.
    #[default]
    Editing,
    /// Sent, waiting for the daemon.
    Submitting,
    /// The daemon said no; the text is in words.
    Failed(String),
}

/// The add-download dialog's state.
#[derive(Debug, Clone, Default)]
pub struct AddForm {
    link: String,
    folder: String,
    status: FormStatus,
    torrent_file: Option<String>,
    preview: Preview,
    play_early: bool,
    schedule: Schedule,
    video: VideoLook,
    /// The torrent in the file list is a private one.
    private: bool,
    /// Take YouTube videos ([`AddForm::with_youtube`]).
    youtube: bool,
}

/// The line under the link field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hint {
    /// The words.
    pub run: Run,
}

impl AddForm {
    /// A form that saves into `default_folder` (an absolute path; may be empty if unknown).
    pub fn new(default_folder: impl Into<String>) -> Self {
        Self {
            link: String::new(),
            folder: default_folder.into(),
            status: FormStatus::Editing,
            torrent_file: None,
            preview: Preview::None,
            play_early: false,
            schedule: Schedule::default(),
            video: VideoLook::None,
            private: false,
            youtube: false,
        }
    }

    /// Take YouTube videos too: for the desktop app, whose service can get them.
    pub fn with_youtube(mut self) -> Self {
        self.youtube = true;
        self
    }

    /// The one address of the YouTube video behind `url`, where those are taken.
    fn youtube(&self, url: &str) -> Option<String> {
        let page = self.youtube.then(|| ndm_types::youtube_page(url))?;
        page.map(String::from)
    }

    /// The "When" section: now, at a time or in the window, and the two conditions.
    pub fn schedule(&self) -> &Schedule {
        &self.schedule
    }

    /// Change the "When" section.
    pub fn schedule_mut(&mut self) -> &mut Schedule {
        &mut self.schedule
    }

    /// Replace the link text.
    pub fn set_link(&mut self, text: impl Into<String>) {
        let text = text.into();
        if text != self.link {
            // A different link is a different torrent: the old list no longer applies.
            self.preview = Preview::None;
            self.video = VideoLook::None;
        }
        self.link = text;
        if matches!(self.status, FormStatus::Failed(_)) {
            self.status = FormStatus::Editing;
        }
    }

    /// The person chose a `.torrent` file (its path). The link field is ignored from now on.
    pub fn set_torrent_file(&mut self, path: impl Into<String>) {
        self.torrent_file = Some(path.into());
        self.preview = Preview::None;
        self.video = VideoLook::None;
        if matches!(self.status, FormStatus::Failed(_)) {
            self.status = FormStatus::Editing;
        }
    }

    /// Forget the chosen `.torrent` file.
    pub fn clear_torrent_file(&mut self) {
        self.torrent_file = None;
        self.preview = Preview::None;
    }

    /// The chosen `.torrent` file.
    pub fn torrent_file(&self) -> Option<&str> {
        self.torrent_file.as_deref()
    }

    /// Its name without the folder: `ubuntu.torrent`.
    pub fn torrent_file_name(&self) -> Option<String> {
        self.torrent_file
            .as_deref()
            .map(|p| p.rsplit(['/', '\\']).next().unwrap_or(p).to_owned())
    }

    /// Is this a torrent (a `.torrent` file chosen, or a magnet link typed)?
    pub fn is_torrent(&self) -> bool {
        self.torrent_file.is_some() || parse_link(&self.link).is_ok_and(|p| p.magnet)
    }

    /// The link's address, when it is one of a video in pieces.
    pub fn video_link(&self) -> Option<String> {
        if self.torrent_file.is_some() {
            return None;
        }
        parse_link(&self.link).ok().and_then(|p| {
            self.youtube(&p.url)
                .or_else(|| video::is_playlist(&p.url).then_some(p.url))
        })
    }

    /// What is known about that video.
    pub fn video(&self) -> &VideoLook {
        &self.video
    }

    /// The address to ask for its qualities, when that has not been done. From here on
    /// the form cannot be added until the answer is there; a closed site is refused at
    /// once.
    pub fn begin_video(&mut self, strings: &Strings) -> Option<String> {
        let url = self.video_link()?;
        if self.video != VideoLook::None {
            return None;
        }
        if self.youtube(&url).is_none() && video::is_closed(&url) {
            self.video = VideoLook::Refused(strings.t("video-closed"));
            return None;
        }
        self.video = VideoLook::Asking { slow: false };
        Some(url)
    }

    /// The answer is taking long.
    pub fn video_slow(&mut self) {
        if let VideoLook::Asking { slow } = &mut self.video {
            *slow = true;
        }
    }

    /// The answer for `url`; dropped when another link was given meanwhile.
    pub fn set_video(&mut self, strings: &Strings, url: &str, found: Result<HlsInfo, String>) {
        if !matches!(self.video, VideoLook::Asking { .. })
            || self.video_link().as_deref() != Some(url)
        {
            return;
        }
        let video = match found {
            Ok(info) => Video::new(strings, url.to_owned(), None, info),
            Err(reason) => Err(strings.f("video-failed", &[("reason", reason.into())])),
        };
        self.video = match video {
            Ok(v) => VideoLook::Ready(Box::new(v)),
            Err(why) => VideoLook::Refused(why),
        };
        self.status = FormStatus::Editing;
    }

    /// Another quality of it, by its place in the list.
    pub fn choose_quality(&mut self, index: usize) {
        if let VideoLook::Ready(v) = &mut self.video {
            v.choose(index);
        }
    }

    /// The file list should be fetched now: a torrent is chosen and nobody asked yet
    /// (a `.torrent` file is read at once; a magnet link waits for the person to ask).
    pub fn wants_preview(&self) -> bool {
        self.torrent_file.is_some() && self.preview == Preview::None
    }

    /// The file list is being fetched.
    pub fn begin_preview(&mut self) {
        self.preview = Preview::Loading;
    }

    /// The daemon answered with the file list; everything starts selected.
    pub fn set_preview(&mut self, name: impl Into<String>, files: Vec<PickFile>) {
        self.preview = Preview::Ready {
            name: name.into(),
            files: Picker::new(files),
        };
        self.private = false;
    }

    /// The torrent in the file list is private: only those its tracker knows take part.
    pub fn set_private(&mut self, private: bool) {
        self.private = private;
    }

    /// Offer "All my devices": not for a video in pieces, and not for a torrent that is
    /// known to be private.
    pub fn offers_all_devices(&self) -> bool {
        let private = self.private && matches!(self.preview, Preview::Ready { .. });
        self.video_link().is_none() && !private
    }

    /// The daemon could not read the torrent.
    pub fn preview_failed(&mut self, strings: &Strings, reason: &str) {
        self.preview =
            Preview::Failed(strings.f("add-torrent-failed", &[("reason", reason.into())]));
    }

    /// The file list state.
    pub fn preview(&self) -> &Preview {
        &self.preview
    }

    /// Offer "Play as soon as possible": a link whose name is that of a video or audio
    /// file, or that does not tell. (Torrents come from the front anyway.)
    pub fn offers_play_early(&self) -> bool {
        if self.is_torrent() || parse_link(&self.link).is_err() || self.video_link().is_some() {
            return false;
        }
        let path = self.link.split(['?', '#']).next().unwrap_or_default();
        let name = path.rsplit('/').next().unwrap_or_default();
        let known = name.rsplit_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty()
                && (2..=5).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
        });
        ndm_types::media::is_playable(name) || !known
    }

    /// Is it ticked?
    pub fn play_early(&self) -> bool {
        self.play_early && self.offers_play_early()
    }

    /// Tick or untick it.
    pub fn toggle_play_early(&mut self) {
        self.play_early = !self.play_early;
    }

    /// The file list, to change what is ticked.
    pub fn picker_mut(&mut self) -> Option<&mut Picker> {
        match &mut self.preview {
            Preview::Ready { files, .. } => Some(files),
            _ => None,
        }
    }

    /// The file list.
    pub fn picker(&self) -> Option<&Picker> {
        match &self.preview {
            Preview::Ready { files, .. } => Some(files),
            _ => None,
        }
    }

    /// The checked files when the person left some out, else `None` (= all).
    fn selection(&self) -> Option<Vec<u32>> {
        self.picker()
            .filter(|p| !p.all_selected())
            .map(Picker::selection)
    }

    fn first(&self) -> Vec<u32> {
        self.picker().map(Picker::first).unwrap_or_default()
    }

    /// Nothing checked in a list that is shown: there would be nothing to download.
    fn nothing_selected(&self) -> bool {
        self.picker().is_some_and(|p| p.selection().is_empty())
    }

    /// The link text as typed.
    pub fn link(&self) -> &str {
        &self.link
    }

    /// Choose the folder.
    pub fn set_folder(&mut self, folder: impl Into<String>) {
        self.folder = folder.into();
    }

    /// The folder.
    pub fn folder(&self) -> &str {
        &self.folder
    }

    /// The folder for display (`~/models`).
    pub fn folder_display(&self, home: Option<&str>) -> String {
        text::tilde(&self.folder, home)
    }

    /// Where the form is.
    pub fn status(&self) -> &FormStatus {
        &self.status
    }

    /// The link was sent.
    pub fn begin_submit(&mut self) {
        self.status = FormStatus::Submitting;
    }

    /// The daemon refused or could not be reached.
    pub fn fail(&mut self, strings: &Strings, reason: &str) {
        self.status =
            FormStatus::Failed(strings.f("add-error-failed", &[("reason", reason.into())]));
    }

    /// Show a message in words under the link field (a failed validation or a service error).
    pub fn fail_text(&mut self, text: String) {
        self.status = FormStatus::Failed(text);
    }

    /// Link (or `.torrent` file) and folder both fine, and not already sent.
    pub fn can_submit(&self) -> bool {
        if matches!(self.status, FormStatus::Submitting)
            || !is_absolute(self.folder.trim())
            || self.nothing_selected()
            || self.preview == Preview::Loading
            || matches!(self.video, VideoLook::Asking { .. } | VideoLook::Refused(_))
        {
            return false;
        }
        if self.torrent_file.is_some() {
            // A file is only added once its list is there: the person sees what comes.
            return matches!(self.preview, Preview::Ready { .. });
        }
        parse_link(&self.link).is_ok()
    }

    /// The words under the link field: what is wrong, or what the file will be called.
    pub fn link_hint(&self, s: &Strings) -> Option<Hint> {
        if let FormStatus::Failed(msg) = &self.status {
            return Some(Hint {
                run: Run::new(msg.clone(), Tone::Danger),
            });
        }
        if self.torrent_file.is_some() {
            return match &self.preview {
                Preview::Failed(msg) => Some(Hint {
                    run: Run::new(msg.clone(), Tone::Danger),
                }),
                Preview::Loading | Preview::None => Some(Hint {
                    run: Run::new(s.t("add-torrent-loading"), Tone::Muted),
                }),
                Preview::Ready { .. } => None,
            };
        }
        match &self.video {
            VideoLook::Asking { slow } => {
                let id = if *slow && self.youtube(&self.link).is_some() {
                    "video-looking-slow-youtube"
                } else if *slow {
                    "video-looking-slow"
                } else {
                    "video-looking"
                };
                return Some(Hint {
                    run: Run::new(s.t(id), Tone::Muted),
                });
            }
            VideoLook::Refused(why) => {
                return Some(Hint {
                    run: Run::new(why.clone(), Tone::Danger),
                });
            }
            VideoLook::Ready(_) => return None,
            VideoLook::None => {}
        }
        match parse_link(&self.link) {
            Err(LinkError::Empty) => None,
            Err(LinkError::Invalid) => Some(Hint {
                run: Run::new(s.t("add-error-invalid"), Tone::Danger),
            }),
            Err(LinkError::UnsupportedScheme) => Some(Hint {
                run: Run::new(s.t("add-error-scheme"), Tone::Danger),
            }),
            Err(LinkError::V2Only) => Some(Hint {
                run: Run::new(s.t("add-error-v2"), Tone::Danger),
            }),
            Ok(p) if p.magnet => match &self.preview {
                Preview::Failed(msg) => Some(Hint {
                    run: Run::new(msg.clone(), Tone::Danger),
                }),
                Preview::Loading => Some(Hint {
                    run: Run::new(s.t("add-torrent-loading-magnet"), Tone::Muted),
                }),
                _ => Some(Hint {
                    run: Run::new(s.t("add-magnet-hint"), Tone::Muted),
                }),
            },
            Ok(p) => p.file_name.map(|n| Hint {
                run: Run::new(s.f("add-saved-as", &[("name", n.into())]), Tone::Muted),
            }),
        }
    }

    /// The words under the folder field when it is wrong.
    pub fn folder_hint(&self, s: &Strings, home: Option<&str>) -> Option<Hint> {
        let f = self.folder.trim();
        if f.is_empty() {
            return Some(Hint {
                run: Run::new(s.t("add-error-folder"), Tone::Danger),
            });
        }
        if !is_absolute(f) {
            let example = format!("{}/Downloads", home.unwrap_or("/home/you"));
            return Some(Hint {
                run: Run::new(
                    s.f("add-error-folder-relative", &[("example", example.into())]),
                    Tone::Danger,
                ),
            });
        }
        None
    }

    /// Validate and produce what to send; the error is in words.
    pub fn submit(&self, s: &Strings, home: Option<&str>) -> Result<AddRequest, String> {
        if let Some(h) = self.folder_hint(s, home) {
            return Err(h.run.text);
        }
        if self.nothing_selected() {
            return Err(s.t("add-error-no-files"));
        }
        let schedule = self.schedule.request(s)?;
        if let Some(file) = &self.torrent_file {
            if !matches!(self.preview, Preview::Ready { .. }) {
                return Err(s.t("add-torrent-loading"));
            }
            return Ok(AddRequest {
                url: String::new(),
                folder: self.folder.trim().to_owned(),
                torrent_file: Some(file.clone()),
                select: self.selection(),
                first: self.first(),
                play_early: false,
                schedule,
                video: None,
            });
        }
        let link = parse_link(&self.link).map_err(|e| match e {
            LinkError::Empty => s.t("add-error-empty"),
            LinkError::Invalid => s.t("add-error-invalid"),
            LinkError::UnsupportedScheme => s.t("add-error-scheme"),
            LinkError::V2Only => s.t("add-error-v2"),
        })?;
        let video = match &self.video {
            VideoLook::None => None,
            VideoLook::Asking { .. } => return Err(s.t("video-looking")),
            VideoLook::Refused(why) => return Err(why.clone()),
            VideoLook::Ready(v) => Some(VideoChoice {
                height: v.height(),
                name: v.name().map(str::to_owned),
            }),
        };
        Ok(AddRequest {
            video,
            url: link.url,
            folder: self.folder.trim().to_owned(),
            torrent_file: None,
            select: if link.magnet { self.selection() } else { None },
            first: if link.magnet {
                self.first()
            } else {
                Vec::new()
            },
            play_early: self.play_early(),
            schedule,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(index: u32, path: &str, size: u64) -> PickFile {
        PickFile {
            index,
            path: path.into(),
            size,
            selected: true,
            first: false,
            there: false,
        }
    }

    #[test]
    fn a_torrent_file_is_added_after_its_list_is_shown_and_with_the_chosen_files() {
        let s = Strings::en_us();
        let mut f = AddForm::new("/home/me/dl");
        f.set_torrent_file("/home/me/Downloads/pack.torrent");
        assert!(f.is_torrent() && f.wants_preview());
        assert_eq!(f.torrent_file_name().as_deref(), Some("pack.torrent"));
        assert!(!f.can_submit(), "not before the list is there");
        assert_eq!(f.link_hint(&s).unwrap().run.text, "Reading the file list…");
        f.begin_preview();
        assert!(!f.wants_preview() && !f.can_submit());
        f.set_preview(
            "pack",
            vec![
                choice(0, "a.bin", 500_000_000),
                choice(1, "sub/b.bin", 300_000_000),
                choice(2, "c.txt", 200_000_000),
            ],
        );
        assert!(f.can_submit());
        assert_eq!(f.picker().unwrap().summary(&s), "3 of 3 files · 1.0 GB");
        assert_eq!(
            f.submit(&s, None).unwrap().select,
            None,
            "all files = no list"
        );
        f.picker_mut().unwrap().click(1, false);
        assert_eq!(f.picker().unwrap().summary(&s), "2 of 3 files · 700 MB");
        let r = f.submit(&s, None).unwrap();
        assert_eq!(r.select, Some(vec![0, 2]));
        assert_eq!(
            r.torrent_file.as_deref(),
            Some("/home/me/Downloads/pack.torrent")
        );
        assert_eq!(r.url, "");
        f.picker_mut().unwrap().set_shown(false);
        assert!(!f.can_submit());
        assert_eq!(f.submit(&s, None).unwrap_err(), "Select at least one file.");
        f.picker_mut().unwrap().set_shown(true);
        assert!(f.can_submit());
        f.clear_torrent_file();
        assert!(!f.is_torrent() && !f.can_submit());
    }

    #[test]
    fn a_magnet_link_can_be_added_at_once_or_after_choosing_files() {
        let s = Strings::en_us();
        let mut f = AddForm::new("/dl");
        f.set_link("magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=Pack");
        assert!(
            f.is_torrent() && !f.wants_preview(),
            "the swarm is asked on request"
        );
        assert!(f.can_submit(), "all files, straight away");
        assert!(f.link_hint(&s).unwrap().run.text.contains("Show the files"));
        f.begin_preview();
        assert!(!f.can_submit(), "wait for the list or give up on it");
        f.preview_failed(&s, "no peer answered");
        assert!(f.can_submit());
        assert_eq!(
            f.link_hint(&s).unwrap().run.text,
            "Couldn't read the file list: no peer answered"
        );
        f.set_preview("Pack", vec![choice(0, "a", 10), choice(1, "b", 20)]);
        f.picker_mut().unwrap().click(0, false);
        assert_eq!(f.submit(&s, None).unwrap().select, Some(vec![1]));
        // a different link makes the old list meaningless
        f.set_link("magnet:?xt=urn:btih:0000000000000000000000000000000000000001");
        assert_eq!(*f.preview(), Preview::None);
    }

    #[test]
    fn a_video_in_pieces_is_asked_for_its_qualities_before_it_is_added() {
        let s = Strings::en_us();
        let info = |problem| HlsInfo {
            title: Some("film".into()),
            qualities: [1440, 720]
                .map(|h| ndm_types::HlsQuality {
                    height: Some(h),
                    width: None,
                    bandwidth: None,
                    estimated_bytes: None,
                })
                .into(),
            seconds: 60,
            problem,
        };
        let url = "https://x.org/a/film.m3u8";
        let mut f = AddForm::new("/dl");
        f.set_link(url);
        assert!(!f.offers_play_early());
        assert_eq!(f.begin_video(&s).as_deref(), Some(url));
        assert_eq!(f.begin_video(&s), None, "asked once");
        assert!(!f.can_submit() && f.submit(&s, None).is_err());
        assert_eq!(f.link_hint(&s).unwrap().run.text, s.t("video-looking"));
        f.video_slow();
        assert_eq!(f.link_hint(&s).unwrap().run.text, s.t("video-looking-slow"));
        f.set_video(&s, "https://x.org/other.m3u8", Ok(info(None)));
        assert!(!f.can_submit(), "the answer for another link");
        f.set_video(&s, url, Ok(info(None)));
        assert!(f.can_submit() && f.link_hint(&s).is_none());
        let chosen = |f: &AddForm| f.submit(&s, None).unwrap().video.unwrap();
        assert_eq!(chosen(&f).height, Some(720));
        assert_eq!(chosen(&f).name.as_deref(), Some("film"));
        f.choose_quality(0);
        assert_eq!(chosen(&f).height, Some(1440));

        let failed = "Couldn't get this video: no answer".to_owned();
        for (found, says) in [
            (
                Ok(info(Some(ndm_types::HlsProblem::Live))),
                s.t("video-live"),
            ),
            (Err("no answer".into()), failed),
        ] {
            f.set_link("https://x.org/b.mpd");
            f.set_link(url);
            f.begin_video(&s);
            f.set_video(&s, url, found);
            assert!(!f.can_submit());
            assert_eq!(f.link_hint(&s).unwrap().run.text, says);
            assert_eq!(f.submit(&s, None).unwrap_err(), says);
        }
        f.set_torrent_file("/dl/pack.torrent");
        assert_eq!(
            *f.video(),
            VideoLook::None,
            "the file takes the link's place"
        );
        f.clear_torrent_file();
        assert_eq!(f.begin_video(&s).as_deref(), Some(url), "asked again");
        f.set_link("https://youtube.com/a.m3u8");
        assert_eq!(f.begin_video(&s), None);
        assert_eq!(f.link_hint(&s).unwrap().run.text, s.t("video-closed"));
        // A YouTube video is a video only where the app takes them.
        f.set_link("https://youtu.be/jNQXAC9IVRw?t=5");
        assert_eq!(f.begin_video(&s), None);
        let mut desktop = AddForm::new("/dl").with_youtube();
        desktop.set_link("https://youtu.be/jNQXAC9IVRw?t=5");
        let page = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
        assert_eq!(desktop.begin_video(&s).as_deref(), Some(page));
        desktop.video_slow();
        let slow = desktop.link_hint(&s).unwrap().run.text;
        assert_eq!(slow, s.t("video-looking-slow-youtube"));
        assert!(!desktop.offers_all_devices() && !desktop.offers_play_early());
        desktop.set_video(&s, page, Ok(info(None)));
        assert_eq!(chosen(&desktop).height, Some(720));
        desktop.set_link("https://youtube.com/a.m3u8");
        assert_eq!(desktop.begin_video(&s), None);
        f.set_link("https://x.org/a.mp4");
        assert_eq!(f.begin_video(&s), None);
        assert!(f.can_submit() && f.submit(&s, None).unwrap().video.is_none());
    }

    #[test]
    fn links() {
        let p = parse_link("  https://huggingface.co/m/Llama%20x.gguf?download=true \n").unwrap();
        assert_eq!(
            p.url,
            "https://huggingface.co/m/Llama%20x.gguf?download=true"
        );
        assert_eq!(p.host, "huggingface.co");
        assert_eq!(p.file_name.as_deref(), Some("Llama x.gguf"));
        // as in the mockup: a bare address is taken as https
        let p = parse_link("huggingface.co/meta-llama/Llama-3.1-70B-Instruct-GGUF").unwrap();
        assert_eq!(
            p.url,
            "https://huggingface.co/meta-llama/Llama-3.1-70B-Instruct-GGUF"
        );
        assert_eq!(
            parse_link("HTTP://Example.com/").unwrap().host,
            "Example.com"
        );
        assert_eq!(
            parse_link("http://127.0.0.1:8080/f.bin").unwrap().host,
            "127.0.0.1"
        );
        assert_eq!(parse_link(""), Err(LinkError::Empty));
        assert_eq!(parse_link("   "), Err(LinkError::Empty));
        assert_eq!(parse_link("hello"), Err(LinkError::Invalid));
        assert_eq!(parse_link("two words.com"), Err(LinkError::Invalid));
        assert_eq!(parse_link("https://"), Err(LinkError::Invalid));
        assert_eq!(parse_link("ftp://h/f"), Err(LinkError::UnsupportedScheme));
        // a magnet link is a torrent: it needs a real info-hash
        let m =
            parse_link("magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=My+Pack")
                .unwrap();
        assert!(m.magnet);
        assert_eq!(m.file_name.as_deref(), Some("My Pack"));
        assert_eq!(
            parse_link("magnet:?xt=urn:btih:abc"),
            Err(LinkError::Invalid)
        );
        assert_eq!(parse_link("magnet:?dn=x"), Err(LinkError::Invalid));
        // v2 only: told apart from garbage, so the person gets the real reason
        let v2 = format!("magnet:?xt=urn:btmh:1220{}&dn=x", "ab".repeat(32));
        assert_eq!(parse_link(&v2), Err(LinkError::V2Only));
        let hybrid = format!(
            "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&xt=urn:btmh:1220{}",
            "ab".repeat(32)
        );
        assert!(parse_link(&hybrid).unwrap().magnet);
        assert_eq!(parse_link("://x"), Err(LinkError::Invalid));
    }

    #[test]
    fn clipboard_prefill_only_for_real_links() {
        assert_eq!(
            clipboard_link("https://a.org/f.iso\n").as_deref(),
            Some("https://a.org/f.iso")
        );
        assert_eq!(
            clipboard_link("a.org/f.iso"),
            None,
            "a bare address is not worth pre-filling"
        );
        assert_eq!(clipboard_link("see https://a.org/f.iso"), None);
        assert_eq!(clipboard_link("magnet:?xt=urn:btih:abc"), None);
        let m = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a";
        assert_eq!(clipboard_link(m).as_deref(), Some(m));
        assert_eq!(
            clipboard_link(&format!("https://a.org/{}", "x".repeat(3000))),
            None
        );
        assert_eq!(clipboard_link(""), None);
    }

    #[test]
    fn form_flow() {
        let s = Strings::en_us();
        let mut f = AddForm::new("/home/me/models");
        assert!(!f.can_submit());
        assert_eq!(f.link_hint(&s), None, "no nagging before anything is typed");
        assert_eq!(
            f.submit(&s, Some("/home/me")),
            Err("Paste a link to download.".into())
        );
        f.set_link("not a link");
        assert!(
            f.link_hint(&s)
                .unwrap()
                .run
                .text
                .starts_with("That doesn't look like a link")
        );
        f.set_link("https://h.org/a/b.gguf");
        assert_eq!(f.link_hint(&s).unwrap().run.text, "Will be saved as b.gguf");
        assert!(f.can_submit());
        assert_eq!(f.folder_display(Some("/home/me")), "~/models");
        let req = f.submit(&s, Some("/home/me")).unwrap();
        assert_eq!(
            req,
            AddRequest {
                url: "https://h.org/a/b.gguf".into(),
                folder: "/home/me/models".into(),
                torrent_file: None,
                select: None,
                first: Vec::new(),
                play_early: false,
                schedule: ScheduleRequest::default(),
                video: None,
            }
        );
        f.set_folder("models");
        assert!(!f.can_submit());
        assert_eq!(
            f.submit(&s, Some("/home/me")).unwrap_err(),
            "Choose a full folder path, for example /home/me/Downloads."
        );
        f.set_folder("");
        assert_eq!(
            f.submit(&s, None).unwrap_err(),
            "Choose a folder to save in."
        );
        f.set_folder(r"C:\Users\me\Downloads");
        assert!(f.can_submit());
        f.begin_submit();
        assert!(!f.can_submit(), "no double submit");
        f.fail(&s, "disk not found");
        assert_eq!(
            f.link_hint(&s).unwrap().run.text,
            "Couldn't add it: disk not found"
        );
        f.set_link("https://h.org/c");
        assert_eq!(*f.status(), FormStatus::Editing, "typing clears the error");
    }

    #[test]
    fn playing_early_is_asked_for_and_only_where_it_may_make_sense() {
        let form = |link: &str| {
            let mut f = AddForm::new("/tmp");
            f.set_link(link);
            f
        };
        for yes in [
            "https://e.org/film.mkv",
            "https://e.org/a/film.MP4?token=1",
            "https://e.org/watch?v=1",
            "https://e.org/d/8f3a",
        ] {
            assert!(form(yes).offers_play_early(), "{yes}");
        }
        for no in [
            "https://e.org/disc.iso",
            "https://e.org/a.tar.gz",
            "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a",
            "",
        ] {
            assert!(!form(no).offers_play_early(), "{no}");
        }
        let mut f = form("https://e.org/film.mkv");
        assert!(!f.play_early(), "off unless ticked");
        f.toggle_play_early();
        assert!(f.play_early());
        f.set_link("https://e.org/disc.iso");
        assert!(!f.play_early());
    }
}
