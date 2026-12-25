//! The add sheet and the file list of a torrent: `ndm_view::AddForm` and `ndm_view::Picker`
//! behind a lock. Every change answers with the whole form, ready to draw.

use std::sync::{Arc, Mutex};

use ndm_types::Cookies;
use ndm_view::{AddForm as Form, FileKind, FormStatus, Picker, Preview, Schedule};

use crate::app::{Core, lock};
use crate::page::{self, Look, Shown, Web};
use crate::publish::Target;
use crate::records::*;
use crate::video::{self, Video};

/// A tap in the file list.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PickOp {
    File { index: u32, range: bool },
    First { index: u32 },
    Folder { path: String },
    FolderFirst { path: String },
    Shown { on: bool },
    Query { text: String },
}

fn apply(p: &mut Picker, op: PickOp) {
    match op {
        PickOp::File { index, range } => p.click(index, range),
        PickOp::First { index } => p.click_first(index),
        PickOp::Folder { path } => p.click_folder(&path),
        PickOp::FolderFirst { path } => p.click_folder_first(&path),
        PickOp::Shown { on } => p.set_shown(on),
        PickOp::Query { text } => p.set_query(&text),
    }
}

struct State {
    form: Form,
    target: Target,
    default_target: Target,
    /// The bytes of the chosen `.torrent` file.
    torrent: Option<Vec<u8>>,
    /// The device it is to run on; `None`: this phone.
    place: Option<String>,
    /// Is the link a web page, and what is on it?
    look: Look,
    /// What the link's site needs, when it comes from the page view.
    web: Web,
    /// What the page calls the video behind the link, when the page view found one.
    video: Option<String>,
    /// Counts previews, so a late answer for an earlier link is dropped.
    asked: u64,
}

impl State {
    fn looking(&self) -> Look {
        let link = ndm_view::parse_link(self.form.link());
        Look::Looking(self.video.is_some() || link.is_ok_and(|l| video::is_playlist(&l.url)))
    }
}

/// One add sheet, from opening to "Add".
#[derive(uniffi::Object)]
pub struct AddSheet {
    core: Arc<Core>,
    st: Mutex<State>,
}

impl AddSheet {
    pub(crate) fn new(
        core: Arc<Core>,
        root: String,
        target: Target,
        unmetered: bool,
        on_power: bool,
    ) -> Self {
        let place = core.last_place();
        let mut form = Form::new(root);
        *form.schedule_mut() = Schedule::with_defaults(unmetered, on_power);
        Self {
            core,
            st: Mutex::new(State {
                form,
                default_target: target.clone(),
                target,
                torrent: None,
                place,
                look: Look::None,
                web: Web::default(),
                video: None,
                asked: 0,
            }),
        }
    }

    fn with(&self, f: impl FnOnce(&mut State)) -> AddForm {
        let mut st = lock(&self.st);
        f(&mut st);
        view(&st, self.core.places(offers_all(&st)))
    }
}

impl AddSheet {
    /// What looking at the link brought, unless another link was given meanwhile.
    fn show(&self, asked: u64, found: Look) -> AddForm {
        self.with(|st| {
            if st.asked != asked {
                return;
            }
            if let Look::Page(p) = &found
                && !p.is_empty()
            {
                st.form.set_preview(p.title(), p.files(None));
            }
            st.look = found;
        })
    }
}

/// Ask for a video's qualities; nothing of it is downloaded.
async fn look_at_video(core: &Core, url: String, web: &Web, name: Option<String>) -> Look {
    if video::is_closed(&url) || web.referer.as_deref().is_some_and(video::is_closed) {
        return Look::NoVideo(crate::text("video-closed"));
    }
    let cookies = web.cookies.as_deref().map(Cookies::from_header);
    let found = core
        .svc()
        .inspect_hls(&url, web.headers(), cookies.unwrap_or_default())
        .await;
    match found.map(|info| Video::new(crate::shared_strings(), url, name, info)) {
        Ok(Ok(v)) => Look::Video(Box::new(v)),
        Ok(Err(why)) => Look::NoVideo(why),
        Err(e) => {
            let reason = e.to_string();
            let s = crate::shared_strings();
            Look::NoVideo(s.f("video-failed", &[("reason", reason.into())]))
        }
    }
}

async fn look_at(core: &Core, link: &str, web: &Web, name: Option<String>) -> Look {
    let Some(url) = ndm_view::parse_link(link)
        .ok()
        .and_then(|l| url::Url::parse(&l.url).ok())
    else {
        return Look::File;
    };
    if name.is_some() || video::is_playlist(url.as_str()) {
        return look_at_video(core, url.into(), web, name).await;
    }
    match ndm_sources::page::look(&url, page::USER_AGENT).await {
        Ok(ndm_sources::page::Look::File) => Look::File,
        Ok(ndm_sources::page::Look::Page(p)) => {
            Look::Page(Box::new(Shown::new(url, p, Web::default())))
        }
        Err(e) => Look::Failed(e.to_string()),
    }
}

/// "All my devices" is among the choices: not for a video in pieces, also one that a page
/// turned out to hold, and not for a private torrent.
fn offers_all(st: &State) -> bool {
    st.form.offers_all_devices() && !matches!(st.look, Look::Looking(true) | Look::Video(_))
}

/// The chosen device, as long as it can take a download.
fn place<'a>(st: &'a State, places: &[Place]) -> Option<&'a String> {
    st.place.as_ref().filter(|id| {
        places
            .iter()
            .any(|p| p.available && p.id.as_ref() == Some(id))
    })
}

fn view(st: &State, places: Vec<Place>) -> AddForm {
    let s = crate::shared_strings();
    let f = &st.form;
    let files = match f.preview() {
        Preview::None => FileList::None,
        Preview::Loading => FileList::Loading,
        Preview::Failed(_) => FileList::Failed,
        Preview::Ready { name, files } => FileList::Ready {
            name: name.clone(),
            pick: {
                let mut list = pick(files, s, f.can_submit(), String::new());
                if let Look::Page(p) = &st.look {
                    p.words(files, &mut list);
                }
                list
            },
        },
    };
    let state = match &st.look {
        _ if f.is_torrent() => PageState::None,
        Look::None if ndm_view::parse_link(f.link()).is_ok_and(|l| page::may_be_page(&l.url)) => {
            PageState::Ask
        }
        Look::None | Look::File => PageState::None,
        Look::Looking(video) => PageState::Looking { video: *video },
        Look::Video(v) => video::state(v),
        Look::NoVideo(reason) => PageState::NoVideo {
            reason: reason.clone(),
        },
        Look::Failed(reason) => PageState::Failed {
            reason: reason.clone(),
        },
        Look::Page(p) if p.is_empty() && p.hidden_pictures() == 0 => PageState::Empty,
        Look::Page(p) => PageState::Listed {
            pictures: u32::try_from(p.hidden_pictures()).unwrap_or(u32::MAX),
        },
    };
    // About the page, not about a file called like it.
    let about_page = !matches!(state, PageState::None | PageState::Ask);
    let link = ndm_view::parse_link(f.link()).ok();
    let kind = if f.is_torrent() {
        Some(match f.picker().map(Picker::files) {
            Some([one]) => FileKind::of(&one.path),
            _ => FileKind::Folder,
        })
    } else if matches!(
        state,
        PageState::Video { .. } | PageState::Looking { video: true }
    ) {
        Some(FileKind::Video)
    } else {
        link.as_ref()
            .map(|l| FileKind::of(l.file_name.as_deref().unwrap_or_default()))
    };
    let place = place(st, &places).cloned();
    let together = place.as_deref() == Some(crate::devices::ALL_DEVICES);
    // On another device: its folder, and nothing it could not be told.
    let here = place.is_none() || together;
    AddForm {
        places,
        link: f.link().to_owned(),
        torrent_file: f.torrent_file_name(),
        hint: f
            .link_hint(s)
            .filter(|_| !about_page || matches!(f.status(), FormStatus::Failed(_)))
            .map(|h| (&h.run).into()),
        kind: kind.map(Into::into),
        folder: st.target.label.clone(),
        custom_folder: st.target.tree_uri.is_some(),
        can_show_files: link.is_some_and(|l| l.magnet)
            && f.torrent_file().is_none()
            && matches!(f.preview(), Preview::None | Preview::Failed(_)),
        files,
        here,
        together,
        // Shared parts come from all over the file.
        offers_play_early: here && !together && !about_page && f.offers_play_early(),
        play_early: f.play_early(),
        when: match f.schedule().when() {
            ndm_view::When::At => When::At,
            _ => When::Now,
        },
        at_text: f.schedule().at_text().to_owned(),
        unmetered: f.schedule().unmetered(),
        on_power: f.schedule().on_power(),
        can_submit: f.can_submit() && !matches!(st.look, Look::Looking(_) | Look::NoVideo(_)),
        page: state,
        submitting: matches!(f.status(), FormStatus::Submitting),
        place,
    }
}

#[uniffi::export]
impl AddSheet {
    pub fn now(&self) -> AddForm {
        self.with(|_| {})
    }

    pub fn set_link(&self, text: String) -> AddForm {
        self.with(|st| {
            if text != st.form.link() {
                st.asked += 1;
                st.look = Look::None;
                st.web = Web::default();
                st.video = None;
            }
            st.form.set_link(text);
        })
    }

    /// The link is known to be one to a file: a browser or a page handed it over. Looking
    /// would ask for it once more, and some links work only once.
    pub fn is_file(&self) -> AddForm {
        self.with(|st| st.look = Look::File)
    }

    /// A download the page view caught, with what its site needs to give it out.
    pub fn set_caught(
        &self,
        url: String,
        cookies: Option<String>,
        user_agent: Option<String>,
        referer: Option<String>,
    ) -> AddForm {
        self.with(|st| {
            st.asked += 1;
            st.torrent = None;
            st.form.clear_torrent_file();
            st.form.set_link(url);
            st.look = Look::File;
            st.video = None;
            st.web = Web::caught(st.form.link(), cookies, user_agent, referer.as_deref());
        })
    }

    /// A video in pieces the page view found, called `name` there. Call `look` next.
    pub fn set_stream(
        &self,
        url: String,
        name: String,
        cookies: Option<String>,
        user_agent: Option<String>,
        referer: Option<String>,
    ) -> AddForm {
        self.set_caught(url, cookies, user_agent, referer);
        self.with(|st| {
            st.video = Some(name);
            st.look = Look::Looking(true);
        })
    }

    /// Another quality of the video, by its place in the list.
    pub fn choose_quality(&self, index: u32) -> AddForm {
        self.with(|st| {
            if let Look::Video(v) = &mut st.look {
                v.choose(index as usize);
            }
        })
    }

    /// The link is being looked at: what to draw until `look` answers.
    pub fn begin_look(&self) -> AddForm {
        self.with(|st| st.look = st.looking())
    }

    /// Ask the link's site whether it is a page, and which files are on it.
    pub async fn look(&self) -> AddForm {
        let (link, asked, web, name) = {
            let mut st = lock(&self.st);
            st.look = st.looking();
            let link = st.form.link().trim().to_owned();
            (link, st.asked, st.web.clone(), st.video.clone())
        };
        let found = self
            .core
            .on_rt(move |c| async move { look_at(&c, &link, &web, name).await })
            .await
            .unwrap_or(Look::File);
        self.show(asked, found)
    }

    /// The page as the page view shows it: also what its scripts made, and what is behind a
    /// login.
    pub async fn read_page(
        &self,
        url: String,
        html: String,
        cookies: Option<String>,
        user_agent: String,
    ) -> AddForm {
        let asked = {
            let mut st = lock(&self.st);
            st.asked += 1;
            st.torrent = None;
            st.form.clear_torrent_file();
            st.form.set_link(url.clone());
            st.web = Web::default();
            st.video = None;
            st.look = Look::Looking(false);
            st.asked
        };
        let found = self
            .core
            .on_rt(move |_| async move {
                let Ok(base) = url::Url::parse(&url) else {
                    return Look::File;
                };
                let login: Vec<_> = cookies
                    .iter()
                    .map(|c| ("Cookie".to_owned(), c.clone()))
                    .collect();
                let found = ndm_sources::page::read(&base, &html);
                let found = ndm_sources::page::measure(&base, found, &user_agent, &login).await;
                let web = Web {
                    cookies,
                    user_agent: Some(user_agent),
                    referer: None,
                };
                Look::Page(Box::new(Shown::new(base, found, web)))
            })
            .await
            .unwrap_or(Look::File);
        self.show(asked, found)
    }

    /// List the page's pictures too.
    pub fn show_pictures(&self) -> AddForm {
        self.with(|st| {
            if let Look::Page(p) = &mut st.look {
                p.show_pictures();
                let files = p.files(st.form.picker());
                st.form.set_preview(p.title(), files);
            }
        })
    }

    /// The content of a `.torrent` file. Call `load_files` next.
    pub fn set_torrent(&self, name: String, bytes: Vec<u8>) -> AddForm {
        self.with(|st| {
            st.asked += 1;
            st.torrent = Some(bytes);
            st.form.set_torrent_file(name);
        })
    }

    pub fn clear_torrent(&self) -> AddForm {
        self.with(|st| {
            st.asked += 1;
            st.torrent = None;
            st.form.clear_torrent_file();
        })
    }

    /// Save this one download elsewhere (`None`: the usual folder).
    pub fn set_folder(&self, tree_uri: Option<String>, label: String) -> AddForm {
        self.with(|st| {
            st.target = match tree_uri {
                Some(u) => Target {
                    tree_uri: Some(u),
                    label,
                },
                None => st.default_target.clone(),
            };
        })
    }

    /// "Download on" (`None`: this phone). Remembered for the next time.
    pub fn set_place(&self, device: Option<String>) -> AddForm {
        self.core.remember_place(device.as_deref());
        self.with(|st| st.place = device)
    }

    pub fn toggle_play_early(&self) -> AddForm {
        self.with(|st| st.form.toggle_play_early())
    }

    pub fn set_when(&self, when: When, at_text: String) -> AddForm {
        self.with(|st| {
            let s = st.form.schedule_mut();
            s.set_when(match when {
                When::Now => ndm_view::When::Now,
                When::At => ndm_view::When::At,
            });
            s.set_at_text(at_text);
        })
    }

    pub fn set_conditions(&self, unmetered: bool, on_power: bool) -> AddForm {
        self.with(|st| {
            st.form.schedule_mut().set_unmetered(unmetered);
            st.form.schedule_mut().set_on_power(on_power);
        })
    }

    pub fn pick(&self, op: PickOp) -> AddForm {
        self.with(|st| {
            if let Some(p) = st.form.picker_mut() {
                apply(p, op);
            }
        })
    }

    /// The list is being fetched: what to draw until `load_files` answers.
    pub fn begin_files(&self) -> AddForm {
        self.with(|st| st.form.begin_preview())
    }

    /// Read the torrent's file list; a magnet link asks the swarm, which can take minutes.
    pub async fn load_files(&self) -> AddForm {
        let (link, torrent, asked) = {
            let mut st = lock(&self.st);
            st.form.begin_preview();
            (
                st.form.link().trim().to_owned(),
                st.torrent.clone(),
                st.asked,
            )
        };
        let r = self
            .core
            .on_rt(move |c| async move { c.inspect(&link, torrent).await })
            .await
            .unwrap_or_else(|| Err(String::new()));
        self.with(|st| {
            if st.asked != asked {
                return;
            }
            match r {
                Ok((name, files, private)) => {
                    st.form.set_preview(name, files);
                    st.form.set_private(private);
                }
                Err(e) => st.form.preview_failed(crate::shared_strings(), &e),
            }
        })
    }

    /// Add it, or everything ticked on a page.
    pub async fn submit(&self) -> Submitted {
        let s = crate::shared_strings();
        let places = self.core.places(offers_all(&lock(&self.st)));
        let (req, torrent, target, device, web, items, video) = {
            let mut st = lock(&self.st);
            match st.form.submit(s, None) {
                Ok(r) => {
                    st.form.begin_submit();
                    let device = place(&st, &places).cloned();
                    let items = match (&st.look, st.form.picker()) {
                        (Look::Page(p), Some(ticked)) => Some(p.chosen(ticked)),
                        _ => None,
                    };
                    let video = match &st.look {
                        Look::Video(v) => Some(v.source().map_err(|e| e.to_string())),
                        _ => None,
                    };
                    (
                        r,
                        st.torrent.clone(),
                        st.target.clone(),
                        device,
                        st.web.clone(),
                        items,
                        video,
                    )
                }
                Err(e) => {
                    st.form.fail_text(e);
                    return Submitted {
                        added: false,
                        note: None,
                        form: view(&st, places),
                    };
                }
            }
        };
        let r = self
            .core
            .on_rt(move |c| async move {
                match (items, video) {
                    (_, Some(source)) => c.submit_source(&req, source?, &web, target, device).await,
                    (Some(items), _) => c.submit_page(req, items, target, device).await,
                    (None, None) => c.submit(req, torrent, web, target, device).await,
                }
            })
            .await
            .unwrap_or_else(|| Err(String::new()));
        let note = r.as_ref().ok().cloned().flatten();
        let added = r.is_ok();
        let form = self.with(|st| {
            if let Err(e) = r {
                st.form.fail(s, &e);
            }
        });
        Submitted { added, note, form }
    }
}

/// The file list of a torrent that is in the list.
#[derive(uniffi::Object)]
pub struct JobPicker {
    core: Arc<Core>,
    key: String,
    finished: bool,
    picker: Mutex<Picker>,
}

impl JobPicker {
    pub(crate) fn new(core: Arc<Core>, key: String, finished: bool, picker: Picker) -> Self {
        Self {
            core,
            key,
            finished,
            picker: Mutex::new(picker),
        }
    }

    fn view(&self, p: &Picker) -> Pick {
        let s = crate::shared_strings();
        let can = if self.finished {
            !p.missing().is_empty()
        } else {
            !p.selection().is_empty()
        };
        let label = if self.finished {
            "pick-download"
        } else {
            "pick-save"
        };
        pick(p, s, can, s.t(label))
    }
}

#[uniffi::export]
impl JobPicker {
    pub fn now(&self) -> Pick {
        self.view(&lock(&self.picker))
    }

    pub fn pick(&self, op: PickOp) -> Pick {
        let mut p = lock(&self.picker);
        apply(&mut p, op);
        self.view(&p)
    }

    /// Carry out the choice; the error is in words.
    pub async fn save(&self) -> Option<String> {
        let (key, finished, p) = (self.key.clone(), self.finished, lock(&self.picker).clone());
        self.core
            .on_rt(move |c| async move { c.select_files(&key, finished, &p).await.err() })
            .await
            .flatten()
    }
}
