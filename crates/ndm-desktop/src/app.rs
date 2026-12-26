//! The main window: sidebar, list, details pane, add dialog, confirmations.
//! All logic lives in `ndm-view`; this file only draws and forwards input.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::TitleBar;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{VirtualListScrollHandle, v_virtual_list};
use gpui_kit::prelude::*;
use gpui_kit::*;
use ndm_client::{DeleteMode, Settings};
use ndm_view::{
    Action, AddForm, Bulk, CheckAction, Coalescer, DetailsVm, Filter, Notice, PickFile, Piece,
    Presenter, Preview, RowId, RowVm, Run, Segment, VideoLook, ViewCtx, format,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

mod automation;
mod devices;
mod files;
mod history;
mod look;
mod settings;

use look::{action_icon, filter_icon, icon};

use crate::bridge::{Cmd, DeviceCmd, Msg};
use crate::colors::{Colors, shadows, with_opacity};
use crate::theme;
use crate::tray::{TrayCmd, TrayHandle, TrayState};

/// Row height in the list (name, secondary line, bar and breathing room).
/// How long a link to a video stays unchanged before its site is asked.
const VIDEO_PAUSE: Duration = Duration::from_millis(400);
/// After this long the dialog says that the site is slow.
const VIDEO_SLOW: Duration = Duration::from_secs(5);

const ROW_H: f32 = 84.0;

/// How much a button asks to be pressed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// The one thing to do here.
    Primary,
    /// The likely next step.
    Tonal,
    /// Everything else.
    Plain,
    /// Cannot be undone.
    Danger,
}

actions!(
    ndm,
    [
        AddDownload,
        TogglePause,
        TrashSelected,
        DeleteSelected,
        UndoDelete,
        SelectUp,
        SelectDown,
        FocusSearch,
        CloseDialog,
    ]
);

/// Key bindings. "NdmList" is only active while the list has focus, so typing
/// in the search box or the add dialog is never taken over.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-n", AddDownload, Some("NdmApp")),
        KeyBinding::new("cmd-n", AddDownload, Some("NdmApp")),
        KeyBinding::new("ctrl-f", FocusSearch, Some("NdmApp")),
        KeyBinding::new("cmd-f", FocusSearch, Some("NdmApp")),
        KeyBinding::new("space", TogglePause, Some("NdmList")),
        KeyBinding::new("delete", TrashSelected, Some("NdmList")),
        KeyBinding::new("cmd-backspace", TrashSelected, Some("NdmList")),
        KeyBinding::new("shift-delete", DeleteSelected, Some("NdmList")),
        KeyBinding::new("cmd-alt-backspace", DeleteSelected, Some("NdmList")),
        KeyBinding::new("ctrl-z", UndoDelete, Some("NdmApp")),
        KeyBinding::new("cmd-z", UndoDelete, Some("NdmApp")),
        KeyBinding::new("up", SelectUp, Some("NdmList")),
        KeyBinding::new("down", SelectDown, Some("NdmList")),
    ]);
}

/// What the area right of the sidebar shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Page {
    /// The download list and the details pane.
    #[default]
    List,
    /// Download windows, conditions and watched folders.
    Automation,
    /// Finished, failed and cancelled downloads.
    History,
    /// The person's other devices.
    Devices,
    /// Everything that can be set.
    Settings,
}

struct AddDialog {
    form: AddForm,
    link: Entity<InputState>,
    folder: Entity<InputState>,
    /// The time of "At a time".
    at: Entity<InputState>,
    /// The other device that downloads it: id and name.
    device: Option<(String, String)>,
    /// All devices together, for this one.
    together: bool,
    _subs: Vec<Subscription>,
}

enum Confirm {
    /// Pause of a download that would start over.
    Pause(RowId),
    /// "Remove from list" of an unfinished download (its part is deleted).
    Remove(RowId),
    /// "Delete file permanently".
    DeleteFile(RowId),
    /// "Clear history": the keys of the entries that go (list only, never files).
    ClearHistory(Vec<String>),
    /// Take a device out, or disconnect this one.
    Device {
        id: String,
        name: String,
        this: bool,
    },
}

/// The open "More" / right-click menu.
struct MenuState {
    id: RowId,
    pos: Point<Pixels>,
    /// Highlighted entry (keyboard).
    hi: usize,
}

/// The message bar after a delete: "Moved to trash · Undo".
struct Snack {
    key: String,
    name: String,
    undoable: bool,
}

/// How long the message bar stays.
const SNACK_FOR: Duration = Duration::from_secs(8);

/// Start-up options (flags for screenshots and tests).
#[derive(Clone, Default)]
pub struct Options {
    pub dark: bool,
    pub open_add: Option<String>,
    /// Test flag `--add-torrent FILE`: the add dialog opens with this `.torrent` file chosen
    /// (the file picker is a desktop portal and cannot be driven in a test).
    pub torrent_file: Option<String>,
    pub select: Option<usize>,
    pub filter: Option<Filter>,
    pub search: Option<String>,
    pub menu: Option<usize>,
    pub delete_file: Option<usize>,
    pub trash: Option<usize>,
    /// Start on the Automation page.
    pub automation: bool,
    /// Start on this page (`--page settings|history|automation`).
    pub page: Option<String>,
    /// Links and files to open in the add dialog (from the command line or the system).
    pub links: Vec<ndm_link::Target>,
}

pub struct NdmApp {
    c: Colors,
    dark: bool,
    p: Presenter,
    home: Option<String>,
    cmd_tx: UnboundedSender<Cmd>,
    scroll: VirtualListScrollHandle,
    sizes: Rc<Vec<Size<Pixels>>>,
    sizes_revision: u64,
    list_focus: FocusHandle,
    dialog_focus: FocusHandle,
    search: Entity<InputState>,
    /// The speed limit fields of the details pane (a torrent), and what they were last filled for.
    limit_down: Entity<InputState>,
    limit_up: Entity<InputState>,
    limit_synced: Option<(RowId, String, String)>,
    _limit_subs: Vec<Subscription>,
    add: Option<AddDialog>,
    confirm: Option<Confirm>,
    /// "Choose files" of a torrent in the list.
    pick: Option<files::PickDialog>,
    /// The search field and scroll position of the file list that is showing.
    pick_search: Entity<InputState>,
    pick_scroll: VirtualListScrollHandle,
    /// Height of the window, for dialogs that must fit in it.
    window_h: f32,
    /// The window is so narrow that the panels beside the list have to give way.
    narrow: bool,
    menu: Option<MenuState>,
    snack: Option<Snack>,
    snack_gen: u64,
    /// Names of jobs sent to the trash, until the daemon answers.
    trashing: Vec<(String, String)>,
    toast: Option<String>,
    /// Like `toast`, for something to know that is no error.
    note: Option<String>,
    fatal: Option<String>,
    /// The updater's state (words: `UpdateState::view`) and the saved update settings.
    pub update: ndm_view::UpdateState,
    /// `(check automatically, channel)`; `None` until the updater reported them, which it
    /// never does in a build without an update key.
    pub update_prefs: Option<(bool, String)>,
    settings: Option<Settings>,
    /// Windows, default conditions and watched folders, as the daemon last said.
    automation: Option<ndm_client::AutomationView>,
    /// The schedule editor of the details pane.
    job_sched: Option<automation::JobSched>,
    settings_ui: Option<settings::SettingsUi>,
    history_ui: Option<history::HistoryUi>,
    devices: devices::Devices,
    /// Link handlers and browsers (Settings), as the system last said.
    system: crate::bridge::SystemInfo,
    /// The page that is showing.
    page: Page,
    /// Links and `.torrent` files waiting for the add dialog (one at a time).
    pending_links: std::collections::VecDeque<ndm_link::Target>,
    /// Settings of this app (tray, window, links), see `app_settings`.
    app_settings: crate::app_settings::AppSettings,
    /// Links added without the dialog whose answer has not come yet.
    direct_adds: usize,
    /// Counts questions about videos, so a timer for an earlier link does nothing.
    video_asked: u64,
    auto_ui: Option<automation::AutoUi>,
    co: Coalescer,
    started: Instant,
    tray: Option<TrayHandle>,
    tray_state: TrayState,
    login: bool,
    opts: Options,
    selected_once: bool,
    window_visible: bool,
    /// Bytes per second of the last minute, one entry a second.
    speeds: std::collections::VecDeque<u64>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl NdmApp {
    pub fn new(
        opts: Options,
        mut rx: UnboundedReceiver<Msg>,
        cmd_tx: UnboundedSender<Cmd>,
        tray: Option<TrayHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pal = if opts.dark {
            &theme::DARK
        } else {
            &theme::LIGHT
        };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let limit_down = cx.new(|cx| InputState::new(window, cx).placeholder("no limit"));
        let limit_up = cx.new(|cx| InputState::new(window, cx).placeholder("no limit"));
        let limit_subs: Vec<Subscription> = [&limit_down, &limit_up]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.apply_limits(window, cx);
                    }
                })
            })
            .collect();
        let mut p = Presenter::new();
        if let Some(f) = opts.filter {
            p.set_filter(f);
        }
        if let Some(q) = &opts.search {
            p.set_query(q);
        }
        cx.subscribe(&search, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let q = input.read(cx).value();
                this.p.set_query(&q);
                this.sync_sizes();
                cx.notify();
            }
        })
        .detach();
        let hint = p.strings().t("pick-search");
        let pick_search = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        cx.subscribe(&pick_search, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let q = input.read(cx).value();
                this.search_files(&q, cx);
            }
        })
        .detach();
        let this = Self {
            pick: None,
            pick_search,
            pick_scroll: VirtualListScrollHandle::new(),
            window_h: 800.,
            narrow: false,
            c: Colors::new(pal, opts.dark),
            dark: opts.dark,
            p,
            home: directories::UserDirs::new().map(|d| d.home_dir().display().to_string()),
            cmd_tx,
            scroll: VirtualListScrollHandle::new(),
            sizes: Rc::new(Vec::new()),
            sizes_revision: u64::MAX,
            list_focus: cx.focus_handle(),
            dialog_focus: cx.focus_handle(),
            search,
            limit_down,
            limit_up,
            limit_synced: None,
            _limit_subs: limit_subs,
            add: None,
            confirm: None,
            menu: None,
            snack: None,
            snack_gen: 0,
            trashing: Vec::new(),
            toast: None,
            note: None,
            fatal: None,
            update: ndm_view::UpdateState::default(),
            update_prefs: None,
            settings: None,
            automation: None,
            job_sched: None,
            settings_ui: None,
            history_ui: None,
            devices: devices::Devices::default(),
            system: crate::bridge::SystemInfo::default(),
            page: Page::List,
            pending_links: opts.links.iter().cloned().collect(),
            app_settings: crate::app_settings::AppSettings::load(),
            direct_adds: 0,
            video_asked: 0,
            auto_ui: None,
            co: Coalescer::new(),
            started: Instant::now(),
            tray_state: TrayState::default(),
            login: crate::login::enabled(),
            tray,
            opts,
            selected_once: false,
            window_visible: true,
            speeds: std::collections::VecDeque::new(),
        };
        Self::watch_speed(cx);
        // Daemon -> UI. Awaited on GPUI's executor; no runtime bridge needed. Scoped to the
        // entity (not the window), so events keep flowing while the window is hidden.
        cx.spawn(async move |this, cx| {
            while let Some(first) = rx.recv().await {
                let mut batch = vec![first];
                while let Ok(m) = rx.try_recv() {
                    batch.push(m);
                }
                if this.update(cx, |t, cx| t.on_msgs(batch, cx)).is_err() {
                    return;
                }
                // At most 4 flushes per second while events keep coming.
                loop {
                    let due = match this.update(cx, |t, _| t.due_in()) {
                        Ok(d) => d,
                        Err(_) => return,
                    };
                    let Some(ms) = due else { break };
                    if ms > 0 {
                        cx.background_executor()
                            .timer(Duration::from_millis(ms))
                            .await;
                    }
                    let mut more = Vec::new();
                    while let Ok(m) = rx.try_recv() {
                        more.push(m);
                    }
                    if this
                        .update(cx, |t, cx| {
                            t.on_msgs(more, cx);
                            t.flush(cx);
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
        })
        .detach();
        this
    }

    // ---- data in --------------------------------------------------------

    fn clock_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn due_in(&self) -> Option<u64> {
        self.co.due_in(self.clock_ms())
    }

    fn on_msgs(&mut self, msgs: Vec<Msg>, cx: &mut Context<Self>) {
        for m in msgs {
            match m {
                Msg::Input(i) => self.co.push(i),
                Msg::Settings(s) => {
                    self.settings = Some(*s);
                    cx.notify();
                }
                Msg::Automation(a) => {
                    // A dialog opened before the daemon answered takes the defaults now
                    // (only while the person has not touched the "When" section).
                    if let Some(d) = &mut self.add
                        && *d.form.schedule() == ndm_view::Schedule::default()
                    {
                        *d.form.schedule_mut() = ndm_view::Schedule::with_defaults(
                            a.defaults.unmetered,
                            a.defaults.on_power,
                        );
                    }
                    self.automation = Some(*a);
                    cx.notify();
                }
                Msg::Devices(m) => self.on_devices(*m, cx),
                Msg::JobSchedule { key, auto } => self.on_job_schedule(&key, auto.as_ref()),
                Msg::System(info) => {
                    self.system = *info;
                    cx.notify();
                }
                Msg::Error(e) => {
                    self.toast = Some(e);
                    cx.notify();
                }
                Msg::Fatal(e) => {
                    self.fatal = Some(e);
                    cx.notify();
                }
                Msg::Update(m) => self.on_update(m, cx),
                Msg::AddResult(r) => self.on_add_result(r, cx),
                Msg::Preview(r) => self.on_preview(r, cx),
                Msg::Video { url, found } => self.on_video(&url, found, cx),
                Msg::Deleted {
                    key,
                    trashed,
                    undoable,
                } => self.on_deleted(key, trashed, undoable, cx),
            }
        }
        self.flush(cx);
    }

    fn flush(&mut self, cx: &mut Context<Self>) {
        let now = self.clock_ms();
        let Some(inputs) = self.co.poll(now) else {
            return;
        };
        let _need_snapshot = self.p.apply(inputs);
        self.sync_sizes();
        if !self.selected_once && self.p.visible_len() > 0 {
            self.selected_once = true;
            if let Some(n) = self.opts.select {
                self.p.select(self.p.id_at(n));
                if n >= 4 {
                    self.scroll.scroll_to_item(n, ScrollStrategy::Center);
                }
            }
        }
        let notices = self.p.take_notices();
        for n in &notices {
            self.notify_user(n);
        }
        self.push_tray();
        cx.notify();
    }

    fn notify_user(&self, n: &Notice) {
        crate::notify::show(self.p.strings(), n);
    }

    fn sync_sizes(&mut self) {
        let rev = self.p.list_revision();
        let n = self.p.visible_len();
        if self.sizes_revision != rev || self.sizes.len() != n {
            self.sizes_revision = rev;
            self.sizes = Rc::new(vec![size(px(1.), px(ROW_H)); n]);
        }
    }

    fn view_ctx(&self) -> ViewCtx {
        let off = jiff::tz::TimeZone::system()
            .to_offset(jiff::Timestamp::now())
            .seconds()
            / 60;
        ViewCtx {
            now_ms: now_ms(),
            utc_offset_min: off,
            home: self.home.clone(),
            other_devices: self.has_other_devices(),
        }
    }

    // ---- tray -----------------------------------------------------------

    fn push_tray(&mut self) {
        let Some(t) = &self.tray else { return };
        let bulk = self.p.bulk();
        let st = TrayState {
            window_visible: self.window_visible,
            resume: bulk.action == Bulk::Resume,
            bulk_disabled: bulk.disabled,
            login: self.login,
            tooltip: self.p.tray_tooltip(),
        };
        if st != self.tray_state {
            self.tray_state = st.clone();
            t.update(st);
        }
    }

    pub fn set_window_visible(&mut self, v: bool) {
        self.window_visible = v;
        self.push_tray();
    }

    pub fn tray_command(&mut self, cmd: TrayCmd, cx: &mut Context<Self>) {
        match cmd {
            TrayCmd::ToggleWindow => crate::toggle_window(cx),
            TrayCmd::BulkPauseResume => self.bulk(),
            TrayCmd::ToggleLogin => {
                let want = !self.login;
                match crate::login::set(want) {
                    Ok(()) => self.login = want,
                    Err(e) => self.toast = Some(e),
                }
                self.push_tray();
                cx.notify();
            }
            TrayCmd::QuitApp => cx.quit(),
            TrayCmd::QuitAll => {
                let _ = self.cmd_tx.send(Cmd::ShutdownDaemon);
                // Give the request a moment to leave before the process ends.
                cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(400))
                        .await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
        }
    }

    // ---- actions --------------------------------------------------------

    fn bulk(&mut self) {
        match self.p.bulk().action {
            Bulk::Pause => {
                let _ = self.cmd_tx.send(Cmd::Pause(self.p.pause_all_keys()));
                self.note = self.p.pause_all_note();
            }
            Bulk::Resume => {
                self.note = None;
                let _ = self.cmd_tx.send(Cmd::Resume(self.p.resume_all_keys()));
            }
        }
    }

    fn do_action(&mut self, id: RowId, a: Action, cx: &mut Context<Self>) {
        let Some(key) = self.p.key_of(id).cloned() else {
            return;
        };
        self.toast = None;
        self.note = None;
        match a {
            Action::Pause
                if self
                    .p
                    .job(id)
                    .is_some_and(|j| ndm_view::row::pause_starts_over(&j.input)) =>
            {
                self.confirm = Some(Confirm::Pause(id));
            }
            Action::Pause => {
                let _ = self.cmd_tx.send(Cmd::Pause(vec![key]));
            }
            Action::Resume | Action::StartNow | Action::TryAgain => {
                let _ = self.cmd_tx.send(Cmd::Resume(vec![key]));
            }
            Action::Cancel => {
                let _ = self.cmd_tx.send(Cmd::Cancel(key));
            }
            Action::Remove => {
                let ask = self
                    .p
                    .job(id)
                    .is_some_and(|j| ndm_view::row::remove_needs_confirm(&j.input.state));
                if ask {
                    self.confirm = Some(Confirm::Remove(id));
                } else {
                    let _ = self.cmd_tx.send(Cmd::Delete {
                        key,
                        mode: DeleteMode::ListOnly,
                    });
                }
            }
            Action::MoveToTrash => {
                let name = self.p.job(id).map(|j| j.name().to_owned());
                self.trashing.push((key.clone(), name.unwrap_or_default()));
                let _ = self.cmd_tx.send(Cmd::Delete {
                    key,
                    mode: DeleteMode::Trash,
                });
            }
            Action::DeletePermanently => self.confirm = Some(Confirm::DeleteFile(id)),
            Action::Play => self.play(id, None, cx),
            Action::UseAllDevices | Action::OnlyThisDevice => {
                let on = a == Action::UseAllDevices;
                let _ = self.cmd_tx.send(Cmd::Helpers { key, on });
            }
            Action::ShowInFolder => {
                if let Some(j) = self.p.job(id) {
                    let target = j
                        .input
                        .receipt
                        .as_ref()
                        .map(|r| r.path.clone())
                        .unwrap_or_else(|| j.input.dest_dir.clone());
                    let is_file = j.input.receipt.is_some();
                    std::thread::spawn(move || {
                        let r = if is_file {
                            opener::reveal(&target)
                        } else {
                            opener::open(&target)
                        };
                        if let Err(e) = r {
                            tracing::debug!("open folder: {e}");
                        }
                    });
                }
            }
        }
        cx.notify();
    }

    /// A button of the file checks in the details pane.
    fn do_check(&mut self, id: RowId, a: &CheckAction, cx: &mut Context<Self>) {
        let Some(key) = self.p.key_of(id).cloned() else {
            return;
        };
        self.toast = None;
        let trust_new_key = match a {
            CheckAction::CheckAgain => None,
            CheckAction::TrustNewKey(k) => Some(k.clone()),
        };
        let _ = self.cmd_tx.send(Cmd::CheckAgain { key, trust_new_key });
        cx.notify();
    }

    /// The daemon answered a delete. A trashed file gets the message bar (with
    /// Undo only where the daemon says it can bring the file back).
    fn on_deleted(&mut self, key: String, trashed: bool, undoable: bool, cx: &mut Context<Self>) {
        let at = self.trashing.iter().position(|(k, _)| *k == key);
        let name = at.map(|i| self.trashing.remove(i).1).unwrap_or_default();
        if !trashed {
            return;
        }
        self.snack_gen += 1;
        let gen_now = self.snack_gen;
        self.snack = Some(Snack {
            key,
            name,
            undoable,
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SNACK_FOR).await;
            let _ = this.update(cx, |t, cx| {
                if t.snack_gen == gen_now {
                    t.snack = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn undo_delete(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = self.snack.take()
            && s.undoable
        {
            let _ = self.cmd_tx.send(Cmd::Restore(s.key));
        }
        cx.notify();
    }

    fn open_menu(
        &mut self,
        id: RowId,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = Some(MenuState { id, pos, hi: 0 });
        // Whether another device can be offered: it may have been paired or removed since.
        self.send_device(DeviceCmd::Load { jobs: false });
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            window.focus(&self.list_focus, cx);
        }
        cx.notify();
    }

    fn menu_items(&self, id: RowId) -> Vec<Action> {
        self.p
            .job(id)
            .map(|j| ndm_view::row::job_menu(&j.input, self.has_other_devices()))
            .unwrap_or_default()
    }

    fn select(&mut self, id: RowId, window: &mut Window, cx: &mut Context<Self>) {
        self.p.select(Some(id));
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(ix) = self.p.select_relative(delta) {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    // ---- add dialog -----------------------------------------------------

    fn default_folder(&self) -> String {
        if let Some(d) = self
            .settings
            .as_ref()
            .and_then(|s| s.default_download_dir.clone())
        {
            return d;
        }
        directories::UserDirs::new()
            .and_then(|d| d.download_dir().map(|p| p.display().to_string()))
            .or_else(|| self.home.as_ref().map(|h| format!("{h}/Downloads")))
            .unwrap_or_default()
    }

    pub fn open_add(
        &mut self,
        prefill: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_add(prefill, false, window, cx);
    }

    /// [`Self::open_add`]. `quiet`: ask the link's site nothing until the person acts.
    fn show_add(
        &mut self,
        prefill: Option<String>,
        quiet: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.add.is_some() {
            return;
        }
        let clip = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .and_then(|t| ndm_view::clipboard_link(&t));
        let link_text = prefill.or(clip).unwrap_or_default();
        let mut form = AddForm::new(self.default_folder()).with_youtube();
        form.set_link(link_text.clone());
        let link = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste a link")
                .default_value(link_text)
        });
        if let Some(a) = &self.automation {
            *form.schedule_mut() =
                ndm_view::Schedule::with_defaults(a.defaults.unmetered, a.defaults.on_power);
        }
        let folder_text = form.folder().to_owned();
        let folder = cx.new(|cx| InputState::new(window, cx).default_value(folder_text));
        let at_placeholder = self.p.strings().t("add-when-time-placeholder");
        let at = cx.new(|cx| InputState::new(window, cx).placeholder(at_placeholder));
        let s1 = cx.subscribe_in(
            &link,
            window,
            |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let v = input.read(cx).value();
                    if let Some(a) = &mut this.add {
                        a.form.set_link(v.to_string());
                    }
                    this.ask_video(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.submit_add(window, cx),
                _ => {}
            },
        );
        let s2 = cx.subscribe_in(
            &folder,
            window,
            |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let v = input.read(cx).value();
                    if let Some(a) = &mut this.add {
                        a.form.set_folder(v.to_string());
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.submit_add(window, cx),
                _ => {}
            },
        );
        let s3 = cx.subscribe_in(
            &at,
            window,
            |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let v = input.read(cx).value();
                    if let Some(a) = &mut this.add {
                        a.form.schedule_mut().set_at_text(v.to_string());
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.submit_add(window, cx),
                _ => {}
            },
        );
        self.reset_file_search(window, cx);
        link.update(cx, |s, cx| s.focus(window, cx));
        self.add = Some(AddDialog {
            form,
            link,
            folder,
            at,
            device: None,
            together: false,
            _subs: vec![s1, s2, s3],
        });
        if !quiet {
            self.ask_video(cx);
        }
        cx.notify();
    }

    /// Links and files from the system (or a second launch): queued, then opened one at a
    /// time in the add dialog. Nothing is downloaded until the person presses Add, unless
    /// they turned off "Ask before adding links" in Settings.
    pub fn open_links(&mut self, targets: Vec<ndm_link::Target>, cx: &mut Context<Self>) {
        self.pending_links.extend(targets);
        cx.notify();
    }

    fn take_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use ndm_link::Target;
        if self.add.is_some() || self.confirm.is_some() {
            return;
        }
        let Some(t) = self.pending_links.pop_front() else {
            return;
        };
        // A page can make such a link to have something on the local network asked.
        let local = matches!(&t, Target::Url(url) if ndm_link::is_local(url));
        let direct = !self.app_settings.ask_before_adding && self.settings.is_some() && !local;
        match t {
            Target::Show => {}
            Target::Url(url) if direct => self.add_directly(url, None),
            Target::TorrentFile(path) if direct => {
                self.add_directly(String::new(), Some(path.display().to_string()));
            }
            Target::Url(url) => self.show_add(Some(url), local, window, cx),
            Target::TorrentFile(path) => {
                // An empty prefill: do not offer the clipboard's link next to a chosen file.
                self.open_add(Some(String::new()), window, cx);
                if let Some(a) = &mut self.add {
                    a.form.set_torrent_file(path.display().to_string());
                    self.request_preview(cx);
                }
            }
        }
        cx.notify();
    }

    /// "Ask before adding links" is off: add it now, into the default folder.
    fn add_directly(&mut self, url: String, torrent_file: Option<String>) {
        let schedule =
            self.automation
                .as_ref()
                .map_or_else(Default::default, |a| ndm_view::ScheduleRequest {
                    unmetered: a.defaults.unmetered,
                    on_power: a.defaults.on_power,
                    ..Default::default()
                });
        self.direct_adds += 1;
        let _ = self.cmd_tx.send(Cmd::Add {
            url,
            folder: self.default_folder(),
            torrent_file,
            select: None,
            first: Vec::new(),
            play_early: false,
            together: false,
            schedule,
            video: None,
        });
    }

    fn close_dialogs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add = None;
        self.confirm = None;
        self.pick = None;
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    fn submit_add(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = &mut self.add else { return };
        // Enter while the site has not answered: wait, without a complaint.
        if matches!(a.form.video(), VideoLook::Asking { .. }) {
            return;
        }
        let strings = self.p.strings();
        match a.form.submit(strings, self.home.as_deref()) {
            Ok(req) => {
                a.form.begin_submit();
                if let Some((device, _)) = &a.device {
                    let _ = self.cmd_tx.send(Cmd::AddOn {
                        device: device.clone(),
                        url: req.url,
                        torrent_file: req.torrent_file,
                        select: req.select,
                        first: req.first,
                        video: req.video,
                    });
                    cx.notify();
                    return;
                }
                let _ = self.cmd_tx.send(Cmd::Add {
                    url: req.url,
                    folder: req.folder,
                    torrent_file: req.torrent_file,
                    select: req.select,
                    first: req.first,
                    // Shared parts come from all over the file.
                    play_early: req.play_early && !a.together,
                    together: a.together && a.form.offers_all_devices() && req.video.is_none(),
                    schedule: req.schedule,
                    video: req.video,
                });
            }
            Err(msg) => a.form.fail_text(msg),
        }
        cx.notify();
    }

    fn on_add_result(&mut self, r: Result<(), String>, cx: &mut Context<Self>) {
        // The answer to a link added without the dialog: never touches an open dialog.
        if self.direct_adds > 0 {
            self.direct_adds -= 1;
            if let Err(e) = r {
                self.toast = Some(e);
            }
            cx.notify();
            return;
        }
        match r {
            Ok(()) => {
                // It will not show up in the list here.
                self.note = self.add.take().and_then(|a| a.device).map(|(_, name)| {
                    let name = [("name", name.into())];
                    self.p.strings().f("add-device-sent", &name)
                });
            }
            Err(reason) => {
                let strings = self.p.strings();
                if let Some(a) = &mut self.add {
                    a.form.fail(strings, &reason);
                }
            }
        }
        cx.notify();
    }

    /// A link to a video in pieces in the add dialog is asked for its qualities, once
    /// typing pauses.
    fn ask_video(&mut self, cx: &mut Context<Self>) {
        let strings = self.p.strings();
        let Some(a) = &mut self.add else { return };
        let Some(url) = a.form.begin_video(strings) else {
            return;
        };
        self.video_asked += 1;
        let asked = self.video_asked;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(VIDEO_PAUSE).await;
            // Another link since: that one has its own turn.
            let _ = this.update(cx, |t, _| {
                if t.video_asked == asked && t.add.is_some() {
                    let _ = t.cmd_tx.send(Cmd::InspectVideo { url });
                }
            });
            cx.background_executor().timer(VIDEO_SLOW).await;
            let _ = this.update(cx, |t, cx| {
                if t.video_asked == asked
                    && let Some(a) = &mut t.add
                {
                    a.form.video_slow();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn on_video(
        &mut self,
        url: &str,
        found: Result<ndm_types::HlsInfo, String>,
        cx: &mut Context<Self>,
    ) {
        let strings = self.p.strings();
        if let Some(a) = &mut self.add {
            a.form.set_video(strings, url, found);
        }
        cx.notify();
    }

    /// Ask the daemon for the file list of the torrent in the add dialog.
    fn request_preview(&mut self, cx: &mut Context<Self>) {
        let Some(a) = &mut self.add else { return };
        let (magnet, torrent_file) = match a.form.torrent_file() {
            Some(f) => (None, Some(f.to_owned())),
            None => (Some(a.form.link().trim().to_owned()), None),
        };
        a.form.begin_preview();
        let _ = self.cmd_tx.send(Cmd::Inspect {
            magnet,
            torrent_file,
        });
        cx.notify();
    }

    fn on_preview(
        &mut self,
        r: Result<(String, Vec<PickFile>, bool), String>,
        cx: &mut Context<Self>,
    ) {
        let strings = self.p.strings();
        if let Some(a) = &mut self.add {
            match r {
                Ok((name, files, private)) => {
                    a.form.set_preview(name, files);
                    a.form.set_private(private);
                    // What is in the search field applies to the list below it.
                    let q = self.pick_search.read(cx).value();
                    if let Some(p) = a.form.picker_mut() {
                        p.set_query(&q);
                    }
                }
                Err(reason) => a.form.preview_failed(strings, &reason),
            }
        }
        cx.notify();
    }

    /// Fill the speed limit fields when another job (or another limit) is shown.
    fn sync_limit_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let want = self
            .p
            .details(&self.view_ctx())
            .and_then(|d| d.limits.map(|l| (d.id, l.down, l.up)));
        if want == self.limit_synced {
            return;
        }
        if let Some((_, down, up)) = &want {
            self.limit_down
                .update(cx, |s, cx| s.set_value(down.clone(), window, cx));
            self.limit_up
                .update(cx, |s, cx| s.set_value(up.clone(), window, cx));
        }
        self.limit_synced = want;
    }

    /// Enter in a limit field: send both fields to the daemon (`2M`, `500K`, `off` or empty = no limit).
    fn apply_limits(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, _, _)) = self.limit_synced.clone() else {
            return;
        };
        let Some(j) = self.p.job(id) else { return };
        let key = j.input.key.clone();
        let read = |input: &Entity<InputState>| -> Result<Option<u64>, ()> {
            let v = input.read(cx).value();
            if v.trim().is_empty() {
                return Ok(None);
            }
            ndm_types::torrent::parse_rate(&v).map_err(|_| ())
        };
        match (read(&self.limit_down), read(&self.limit_up)) {
            (Ok(down), Ok(up)) => {
                let _ = self.cmd_tx.send(Cmd::SetLimits { key, down, up });
            }
            _ => self.toast = Some(self.p.strings().t("details-limit-bad")),
        }
        cx.notify();
    }

    fn choose_torrent_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
        std::thread::spawn(move || {
            let d = rfd::FileDialog::new()
                .set_title("Choose .torrent file")
                .add_filter("Torrent", &["torrent"]);
            let _ = tx.send(d.pick_file().map(|p| p.display().to_string()));
        });
        cx.spawn_in(window, async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(Some(path)) => {
                        this.update_in(cx, |t, _window, cx| {
                            if let Some(a) = &mut t.add {
                                a.form.set_torrent_file(path);
                            }
                            // A file is read at once: the person sees its files before anything starts.
                            t.request_preview(cx);
                        })
                        .ok();
                        return;
                    }
                    Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(150))
                            .await;
                    }
                }
            }
        })
        .detach();
    }

    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start = self
            .add
            .as_ref()
            .map(|a| a.form.folder().to_owned())
            .unwrap_or_default();
        let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
        std::thread::spawn(move || {
            let mut d = rfd::FileDialog::new().set_title("Choose folder");
            if !start.is_empty() {
                d = d.set_directory(&start);
            }
            let _ = tx.send(d.pick_folder().map(|p| p.display().to_string()));
        });
        cx.spawn_in(window, async move |this, cx| {
            // Poll the std channel; the dialog is a rare, human-speed event.
            loop {
                match rx.try_recv() {
                    Ok(Some(path)) => {
                        this.update_in(cx, |t, window, cx| {
                            if let Some(a) = &mut t.add {
                                a.form.set_folder(path.clone());
                                a.folder.update(cx, |s, cx| s.set_value(path, window, cx));
                            }
                            cx.notify();
                        })
                        .ok();
                        return;
                    }
                    Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(150))
                            .await;
                    }
                }
            }
        })
        .detach();
    }
}

// ======================================================================
// Drawing
// ======================================================================

fn runs(c: &Colors, rs: &[Run]) -> Div {
    div()
        .flex()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .children(
            rs.iter()
                .map(|r| div().text_color(c.tone(r.tone)).child(r.text.clone())),
        )
}

/// Like [`runs`], but the text wraps (a sentence, not a one-line status).
fn sentence(c: &Colors, rs: &[Run]) -> Div {
    div()
        .flex()
        .items_start()
        .min_w_0()
        .children(rs.iter().map(|r| {
            div()
                .min_w_0()
                .text_color(c.tone(r.tone))
                .child(r.text.clone())
        }))
}

/// Sizes, speeds and percentages: digits of equal width, so that they do not jump about.
fn figure<T: Styled>(d: T) -> T {
    d.font_features(FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)])))
        .text_size(px(13.))
        .line_height(px(18.))
}

impl NdmApp {
    fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        primary: bool,
        cx: &mut Context<Self>,
        on: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let look = if primary { Look::Primary } else { Look::Plain };
        self.icon_text_button(id, None, label, look, cx, on)
    }

    fn icon_text_button(
        &self,
        id: impl Into<ElementId>,
        path: Option<&'static str>,
        label: impl Into<SharedString>,
        look: Look,
        cx: &mut Context<Self>,
        on: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let c = self.c;
        let label: SharedString = label.into();
        let ink = match look {
            Look::Primary | Look::Danger => c.on_accent,
            Look::Tonal => c.accent,
            Look::Plain => c.ink,
        };
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .h(px(if look == Look::Primary { 40. } else { 36. }))
            .px(px(if look == Look::Primary { 20. } else { 14. }))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .cursor_pointer()
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .rounded(px(theme::RADIUS_SM))
            .text_color(ink)
            .map(|d| match look {
                Look::Primary => d
                    .bg(c.accent)
                    .hover(|d| d.bg(with_opacity(c.accent, 0.88)))
                    .active(|d| d.bg(with_opacity(c.accent, 0.76))),
                Look::Danger => d.bg(c.danger).hover(|d| d.bg(with_opacity(c.danger, 0.88))),
                Look::Tonal => d
                    .bg(c.accent_soft)
                    .hover(|d| d.bg(with_opacity(c.accent, 0.2))),
                Look::Plain => d
                    .border_1()
                    .border_color(c.line)
                    .bg(c.surface1)
                    .hover(|d| d.bg(c.surface2)),
            })
            .on_click(cx.listener(move |this, _, window, cx| on(this, window, cx)))
            .children(path.map(|p| icon(p, 16., ink)))
            .child(label)
    }

    fn text_button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        danger: bool,
        cx: &mut Context<Self>,
        on: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let c = self.c;
        let label: SharedString = label.into();
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .h(px(36.))
            .px(px(14.))
            .flex()
            .items_center()
            .cursor_pointer()
            .rounded(px(theme::RADIUS_SM))
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if danger { c.danger } else { c.ink })
            .hover(|d| d.bg(c.surface2))
            .on_click(cx.listener(move |this, _, window, cx| on(this, window, cx)))
            .child(label)
    }

    /// A 28 px icon-only button (Lucide-style 1.5 px stroke icon, named for screen readers).
    fn icon_button(
        &self,
        id: impl Into<ElementId>,
        icon: &'static str,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
        on: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let c = self.c;
        let label: SharedString = label.into();
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .tooltip(move |w, cx| Tooltip::new(label.clone()).build(w, cx))
            .size(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(theme::RADIUS_SM))
            .cursor_pointer()
            .hover(|d| d.bg(c.line))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                on(this, window, cx);
            }))
            .child(svg().path(icon).size(px(16.)).text_color(c.ink_muted))
    }

    /// The icon that opens a video or audio file in a player.
    fn play_icon(
        &self,
        id: impl Into<ElementId>,
        job: RowId,
        file: Option<u32>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let label = self.p.strings().t("action-play");
        self.icon_button(id, "icons/watch.svg", label, cx, move |t, _, cx| {
            t.play(job, file, cx)
        })
    }

    /// "Play as soon as possible": a tick with what it means below.
    fn play_early_tick(
        &self,
        id: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let c = self.c;
        let s = self.p.strings();
        div()
            .id(id)
            .flex()
            .gap(px(8.))
            .cursor_pointer()
            .on_click(cx.listener(move |t, _, _, cx| {
                act(t, cx);
                cx.notify();
            }))
            .child(
                div()
                    .pt(px(1.))
                    .child(self.checkbox("play-early-check", on, s.t("play-early"))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .child(s.t("play-early"))
                    .child(div().text_color(c.ink_muted).child(s.t("play-early-help"))),
            )
    }

    /// The segmented bar: one segment per part, 2 px apart, each filling from its own left edge.
    fn bar(
        &self,
        segs: &[Segment],
        height: f32,
        gap: f32,
        on_selected: bool,
    ) -> impl IntoElement + use<> {
        let c = self.c;
        let track = if on_selected {
            with_opacity(c.accent, 0.16)
        } else {
            c.surface2
        };
        div()
            .flex()
            .gap(px(gap))
            .h(px(height))
            .w_full()
            .children(segs.iter().map(move |s| {
                let mut seg = div()
                    .h_full()
                    .min_w(px(3.))
                    .rounded_full()
                    .bg(track)
                    .overflow_hidden();
                seg.style().flex_grow = Some(s.share.max(0.001));
                seg.style().flex_basis = Some(px(0.).into());
                seg.child(
                    div()
                        .h_full()
                        .w(relative(s.fill))
                        .rounded_full()
                        .bg(c.who(s.who)),
                )
            }))
    }

    fn row_el(
        &self,
        vm: &RowVm,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = self.c;
        let id = vm.id;
        let fix = vm.fix;
        let group: SharedString = format!("rowg-{}", id.0).into();
        let right_top: AnyElement = match fix {
            Some(a) => {
                let label = self.p.strings().t(a.label_id());
                self.button(("fix", id.0 as usize), label, false, cx, move |t, _, cx| {
                    t.do_action(id, a, cx)
                })
                .h(px(30.))
                .text_size(px(13.))
                .into_any_element()
            }
            None => figure(div().flex_none().text_color(c.ink_muted))
                .child(vm.figure.clone())
                .into_any_element(),
        };
        // Inline actions: faint until the pointer is over the row or it is selected (which
        // is where the keyboard is).
        let s = self.p.strings();
        // A finished file has nothing to pause: what one wants there is the file.
        let show = (vm.fix.is_none() && vm.menu.contains(&Action::ShowInFolder))
            .then_some(Action::ShowInFolder);
        let toggle = vm.toggle.or(show).map(|a| {
            let icon = action_icon(a).unwrap_or("icons/play.svg");
            self.icon_button(
                ("toggle", id.0 as usize),
                icon,
                s.t(a.label_id()),
                cx,
                move |t, w, cx| {
                    t.select(id, w, cx);
                    t.do_action(id, a, cx);
                },
            )
        });
        let more = self.icon_button(
            ("more", id.0 as usize),
            "icons/more.svg",
            s.t("action-more"),
            cx,
            move |t, w, cx| {
                t.select(id, w, cx);
                let pos = w.mouse_position();
                t.open_menu(id, pos, w, cx);
            },
        );
        let actions = div()
            .min_w(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(4.))
            .when(!selected, |d| {
                d.opacity(0.55)
                    .group_hover(group.clone(), |s| s.opacity(1.))
            })
            .children(toggle)
            .child(more);
        let play = vm
            .play
            .then(|| self.play_icon(("play", id.0 as usize), id, None, cx));
        let moving = !vm.speed.is_empty();
        div()
            .id(("row", id.0 as usize))
            .group(group)
            .role(Role::ListItem)
            .aria_label(SharedString::from(vm.label.clone()))
            .h(px(ROW_H))
            .w_full()
            .px(px(12.))
            .py(px(2.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.select(id, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    this.select(id, window, cx);
                    let pos = window.mouse_position();
                    this.open_menu(id, pos, window, cx);
                }),
            )
            .child(
                div()
                    .size_full()
                    .rounded(px(theme::RADIUS_MD))
                    .pl(px(12.))
                    .pr(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .when(selected, |d| d.bg(c.accent_soft))
                    .when(!selected, |d| d.hover(|d| d.bg(c.surface0)))
                    .child(self.tile(vm.kind, 44.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .justify_center()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(theme::SPACE_4))
                                    .child(
                                        // The icon follows the name, which gives way to it.
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(px(15.))
                                                    .line_height(px(22.))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(vm.name.clone()),
                                            )
                                            .children(play.map(|p| p.size(px(22.)))),
                                    )
                                    .child(right_top),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(theme::SPACE_4))
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .child(runs(&c, &vm.secondary).flex_1())
                                    .child(
                                        figure(div().flex_none().text_color(c.ink))
                                            .child(vm.speed.clone()),
                                    ),
                            )
                            .when(vm.show_bar, |d| {
                                d.child(
                                    div()
                                        .mt(px(6.))
                                        .flex()
                                        .items_center()
                                        .gap(px(12.))
                                        .child(div().flex_1().child(self.bar(
                                            &vm.segments,
                                            6.,
                                            2.,
                                            selected,
                                        )))
                                        .when(!vm.percent.is_empty(), |d| {
                                            d.child(
                                                figure(div().w(px(34.)).flex_none().text_right())
                                                    .line_height(px(14.))
                                                    .text_size(px(12.))
                                                    .text_color(if moving {
                                                        c.accent
                                                    } else {
                                                        c.ink_muted
                                                    })
                                                    .child(vm.percent.clone()),
                                            )
                                        }),
                                )
                            }),
                    )
                    .child(actions),
            )
    }

    /// The "More" / right-click menu, anchored at the pointer and kept inside the window.
    fn menu_el(&self, m: &MenuState, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.c;
        let s = self.p.strings();
        let items = self.menu_items(m.id);
        let (w, item_h, pad) = (240.0_f32, 34.0_f32, 4.0_f32);
        let sep = items.iter().any(|a| a.is_danger());
        let h = pad * 2.0 + item_h * items.len() as f32 + if sep { 9.0 } else { 0.0 };
        let vp = window.viewport_size();
        let (vw, vh) = (f32::from(vp.width), f32::from(vp.height));
        let x = f32::from(m.pos.x).min(vw - w - 12.0).max(12.0);
        let mut y = f32::from(m.pos.y);
        if y + h > vh - 12.0 {
            y = (y - h).max(12.0);
        }
        let id = m.id;
        let layers = if self.dark {
            shadows(&theme::SHADOW_OVERLAY_DARK)
        } else {
            shadows(&theme::SHADOW_OVERLAY_LIGHT)
        };
        let hi = m.hi;
        let list = items.iter().enumerate().map(|(i, a)| {
            let a = *a;
            let item = div()
                .id(("menu-item", i))
                .role(Role::MenuItem)
                .aria_label(SharedString::from(s.t(a.label_id())))
                .h(px(item_h))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(theme::RADIUS_SM))
                .cursor_pointer()
                .text_size(px(14.))
                .text_color(if a.is_danger() { c.danger } else { c.ink })
                .when(i == hi, |d| d.bg(c.surface2))
                .hover(|d| d.bg(c.surface2))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close_menu(window, cx);
                    this.do_action(id, a, cx);
                }))
                .children(action_icon(a).map(|p| {
                    let col = if a.is_danger() { c.danger } else { c.ink_muted };
                    icon(p, 16., col)
                }))
                .child(s.t(a.label_id()));
            div()
                .when(a.is_danger() && i > 0, |d| {
                    d.child(div().h(px(1.)).mx(px(8.)).my(px(4.)).bg(c.line))
                })
                .child(item)
        });
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("menu-backdrop")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.close_menu(window, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _, window, cx| this.close_menu(window, cx)),
                    ),
            )
            .child(
                div()
                    .id("row-menu")
                    .role(Role::Menu)
                    .aria_label(SharedString::from(s.t("action-more")))
                    .key_context("NdmMenu")
                    .track_focus(&self.dialog_focus)
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(w))
                    .p(px(pad))
                    .occlude()
                    .bg(c.surface1)
                    .border_1()
                    .border_color(c.line)
                    .rounded(px(theme::RADIUS_MD))
                    .shadow(layers)
                    .children(list),
            )
    }

    /// Keys while the menu is open: arrows move, Enter chooses, Escape closes.
    fn menu_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.menu.as_mut() else { return };
        let (id, hi) = (m.id, m.hi);
        let items = self.menu_items(id);
        match key {
            "escape" => self.close_menu(window, cx),
            "down" | "up" if !items.is_empty() => {
                let n = items.len();
                let next = if key == "down" {
                    (hi + 1) % n
                } else {
                    (hi + n - 1) % n
                };
                if let Some(m) = self.menu.as_mut() {
                    m.hi = next;
                }
                cx.notify();
            }
            "enter" | "space" => {
                if let Some(a) = items.get(hi).copied() {
                    self.close_menu(window, cx);
                    self.do_action(id, a, cx);
                }
            }
            _ => {}
        }
    }

    /// The window's title bar, drawn by the app: a transparent strip across the top that
    /// drags the window and maximises on double click, with minimise / maximise / close on
    /// Linux and Windows (macOS keeps its traffic lights). No title text and no background,
    /// so the sidebar and the list run to the top of the window; the content leaves a
    /// 36 px margin there.
    fn title_bar(&self) -> impl IntoElement + use<> {
        let c = self.c;
        div().absolute().top_0().left_0().right_0().child(
            TitleBar::new()
                .bg(gpui_kit::transparent_black())
                .border_color(gpui_kit::transparent_black())
                .text_color(c.ink_muted)
                // The panels begin 8 px inside the window: the buttons sit in the corner of
                // the last one, not across its edge. The strip ends where the pages' own buttons
                // begin (36 px), or it would take their clicks.
                .h(px(36.))
                .pt(px(10.))
                .pr(px(10.)),
        )
    }

    /// "Moved to trash · Undo", bottom left of the list.
    fn snack_el(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let snack = self.snack.as_ref()?;
        let c = self.c;
        let s = self.p.strings();
        let undo_label = s.f("bar-undo-label", &[("name", snack.name.clone().into())]);
        let text = s.t("bar-trashed");
        let layers = if self.dark {
            shadows(&theme::SHADOW_OVERLAY_DARK)
        } else {
            shadows(&theme::SHADOW_OVERLAY_LIGHT)
        };
        Some(
            div()
                .id("snack")
                .role(Role::Status)
                .aria_label(SharedString::from(text.clone()))
                .absolute()
                .left(px(theme::SPACE_6))
                .bottom(px(24.))
                .h(px(40.))
                .pl(px(16.))
                .pr(px(4.))
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded(px(theme::RADIUS_SM))
                .bg(c.surface1)
                .border_1()
                .border_color(c.line_strong)
                .shadow(layers)
                .text_size(px(14.))
                .child(div().child(text))
                .when(snack.undoable, |d| {
                    d.child(div().text_color(c.ink_muted).child("\u{b7}"))
                        .child(
                            div()
                                .id("snack-undo")
                                .role(Role::Button)
                                .aria_label(SharedString::from(undo_label))
                                .h(px(32.))
                                .px(px(10.))
                                .flex()
                                .items_center()
                                .rounded(px(theme::RADIUS_SM))
                                .cursor_pointer()
                                .font_weight(FontWeight::MEDIUM)
                                .hover(|d| d.bg(c.surface2))
                                .on_click(cx.listener(|this, _, _, cx| this.undo_delete(cx)))
                                .child(s.t("bar-undo")),
                        )
                })
                .into_any_element(),
        )
    }

    /// A sidebar line: icon, label, count.
    fn side_line(
        &self,
        id: impl Into<ElementId>,
        path: &'static str,
        label: String,
        on: bool,
    ) -> Stateful<Div> {
        let c = self.c;
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label.clone())
            .h(px(36.))
            .px(px(10.))
            .rounded(px(theme::RADIUS_SM))
            .flex()
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .map(|d| {
                if on {
                    d.bg(with_opacity(c.accent, if self.dark { 0.2 } else { 0.11 }))
                        .text_color(c.accent)
                } else {
                    d.hover(|d| d.bg(c.surface2))
                }
            })
            .child(icon(path, 17., if on { c.accent } else { c.ink_muted }))
            .child(div().flex_1().child(label))
    }

    /// A sidebar entry that opens a page.
    fn nav_item(
        &self,
        id: &'static str,
        path: &'static str,
        label: String,
        page: Page,
        cx: &mut Context<Self>,
        open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        self.side_line(id, path, label, self.page == page)
            .on_click(cx.listener(move |this, _, window, cx| open(this, window, cx)))
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.c;
        let s = self.p.strings();
        let filters = self.p.filters();
        div()
            .w(px(if self.narrow { 196. } else { 232. }))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .px(px(12.))
            .pt(px(28.))
            .pb(px(12.))
            .child(
                div()
                    .id("logo")
                    .role(Role::Image)
                    .aria_label("NDM")
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .child(icon("ndm-mark.svg", 26., c.accent))
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("ndm"),
                    ),
            )
            .child(
                self.icon_text_button(
                    "add-sidebar",
                    Some("icons/plus.svg"),
                    s.t("action-add"),
                    Look::Primary,
                    cx,
                    |t, w, cx| t.open_add(None, w, cx),
                )
                .mt(px(22.))
                .mb(px(20.))
                .w_full(),
            )
            .child(
                div()
                    .id("filters")
                    .role(Role::List)
                    .aria_label("Filters")
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(filters.into_iter().enumerate().map(|(i, f)| {
                        let sel = f.selected && self.page == Page::List;
                        let which = f.filter;
                        let failed = which == Filter::Failed && f.count > 0;
                        let name = format!("{}, {}", f.label, f.count_text);
                        self.side_line(("filter", i), filter_icon(which), f.label, sel)
                            .aria_label(SharedString::from(name))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.page = Page::List;
                                this.p.set_filter(which);
                                this.sync_sizes();
                                this.scroll.set_offset(point(px(0.), px(0.)));
                                cx.notify();
                            }))
                            // No zeros: a number means there is something to see.
                            .when(f.count > 0, |d| {
                                d.child(
                                    div()
                                        .min_w(px(22.))
                                        .h(px(20.))
                                        .px(px(6.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded_full()
                                        .text_size(px(12.))
                                        .map(|d| {
                                            if failed {
                                                d.bg(c.danger_soft).text_color(c.danger)
                                            } else if sel {
                                                d.text_color(c.accent)
                                            } else {
                                                d.text_color(c.ink_muted)
                                            }
                                        })
                                        .child(f.count_text),
                                )
                            })
                    })),
            )
            .child(div().h(px(1.)).mx(px(10.)).my(px(14.)).bg(c.line))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(self.nav_item(
                        "nav-automation",
                        "icons/calendar-clock.svg",
                        s.t("sidebar-automation"),
                        Page::Automation,
                        cx,
                        |this, window, cx| this.open_automation(window, cx),
                    ))
                    .child(self.nav_item(
                        "nav-history",
                        "icons/clock.svg",
                        s.t("sidebar-history"),
                        Page::History,
                        cx,
                        |this, window, cx| this.open_history(window, cx),
                    ))
                    .child(self.nav_item(
                        "nav-settings",
                        "icons/settings.svg",
                        s.t("sidebar-settings"),
                        Page::Settings,
                        cx,
                        |this, window, cx| this.open_settings(window, cx),
                    )),
            )
            .child(div().flex_1())
            .child(self.sidebar_devices(cx))
    }

    fn on_update(&mut self, m: crate::updates::UpdateMsg, cx: &mut Context<Self>) {
        use crate::updates::UpdateMsg;
        match m {
            UpdateMsg::State(s) => self.update = s,
            UpdateMsg::Prefs(auto, channel) => self.update_prefs = Some((auto, channel)),
            UpdateMsg::Quit => cx.quit(),
        }
        cx.notify();
    }

    /// "NDM 0.2.0 is available" / "... is ready. Restart to update." with its button.
    /// The Updates section of Settings shows the same state through `UpdateState::view`.
    fn update_banner_el(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use ndm_view::UpdateAction;
        let vm = self.update.view(self.p.strings());
        if !vm.banner {
            return None;
        }
        let c = self.c;
        let button = vm.action.map(|(action, label)| {
            self.button("update-action", label, false, cx, move |this, _, cx| {
                let cmd = match action {
                    UpdateAction::Install => Some(crate::updates::UpdateCmd::Install),
                    UpdateAction::Restart => Some(crate::updates::UpdateCmd::Restart),
                    UpdateAction::CheckNow => Some(crate::updates::UpdateCmd::Check),
                    UpdateAction::Notes => None,
                };
                if let Some(cmd) = cmd {
                    let _ = this.cmd_tx.send(Cmd::Update(cmd));
                }
                cx.notify();
            })
        });
        Some(
            div()
                .id("update-banner")
                .mx(px(24.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(theme::RADIUS_SM))
                .bg(c.accent_soft)
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(div().text_size(px(14.)).text_color(c.ink).child(vm.text))
                .children(button)
                .into_any_element(),
        )
    }

    fn banner_el(&self) -> Option<AnyElement> {
        let c = self.c;
        let s = self.p.strings();
        let (text, detail, tone, ground) = if let Some(f) = &self.fatal {
            (f.clone(), String::new(), c.danger, c.danger_soft)
        } else if let Some(t) = &self.toast {
            (t.clone(), String::new(), c.danger, c.danger_soft)
        } else if let Some(t) = &self.note {
            (t.clone(), String::new(), c.ink, c.surface2)
        } else {
            let b = self.p.banner()?;
            let detail = if matches!(self.p.connection(), ndm_view::Connection::Offline) {
                s.t("status-offline-detail")
            } else {
                String::new()
            };
            (b, detail, c.warn, c.warn_soft)
        };
        Some(
            div()
                .id("banner")
                .role(Role::Alert)
                .aria_label(SharedString::from(format!("{text} {detail}")))
                .mx(px(24.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(theme::RADIUS_SM))
                .bg(ground)
                .flex()
                .flex_col()
                .child(div().text_size(px(14.)).text_color(tone).child(text))
                .when(!detail.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(13.))
                            .text_color(c.ink_muted)
                            .child(detail),
                    )
                })
                .into_any_element(),
        )
    }

    fn main_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.c;
        let s = self.p.strings();
        let n = self.p.visible_len();
        let selected = self.p.selected();
        let view = cx.entity();
        let list = v_virtual_list(
            view,
            "rows",
            self.sizes.clone(),
            move |this, range, _w, cx| {
                let ctx = this.view_ctx();
                let sel = this.p.selected();
                let mut out = Vec::with_capacity(range.len());
                for ix in range {
                    if let Some(vm) = this.p.row(ix, &ctx) {
                        let is_sel = sel == Some(vm.id);
                        out.push(this.row_el(&vm, is_sel, cx).into_any_element());
                    }
                }
                out
            },
        )
        .track_scroll(&self.scroll);
        let _ = selected;
        let bulk = self.p.bulk();
        self.panel()
            .flex_1()
            .min_w_0()
            .relative()
            .children(self.snack_el(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(16.))
                    .px(px(theme::SPACE_6))
                    .pt(px(28.))
                    .pb(px(16.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id("title")
                                    .role(Role::Heading)
                                    .aria_label(s.t("header-title"))
                                    .text_size(px(26.))
                                    .line_height(px(32.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(s.t("header-title")),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .text_color(c.ink_muted)
                                    .child(self.p.summary_count()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div().w(px(if self.narrow { 130. } else { 220. })).child(
                                    Input::new(&self.search)
                                        .prefix(icon("icons/search.svg", 15., c.ink_muted))
                                        .aria_label(s.t("search-label")),
                                ),
                            )
                            .child({
                                let path = if bulk.action == Bulk::Pause {
                                    "icons/pause.svg"
                                } else {
                                    "icons/play.svg"
                                };
                                let label = bulk.label.clone();
                                let act = |t: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                                    t.bulk();
                                    cx.notify();
                                };
                                let b = if self.narrow {
                                    self.icon_button("bulk", path, label, cx, act)
                                        .size(px(36.))
                                        .border_1()
                                        .border_color(c.line)
                                } else {
                                    self.icon_text_button(
                                        "bulk",
                                        Some(path),
                                        label,
                                        Look::Plain,
                                        cx,
                                        act,
                                    )
                                };
                                if bulk.disabled { b.opacity(0.45) } else { b }
                            }),
                    ),
            )
            .children(self.speed_card())
            .children(self.banner_el().map(|b| div().pb(px(8.)).child(b)))
            .children(self.update_banner_el(cx).map(|b| div().pb(px(8.)).child(b)))
            .child(
                div()
                    .id("list-pane")
                    .key_context("NdmList")
                    .track_focus(&self.list_focus)
                    .on_action(cx.listener(|this, _: &TogglePause, _, cx| {
                        if let Some((id, a)) = this.p.toggle_action() {
                            this.do_action(id, a, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &TrashSelected, _, cx| {
                        if let Some(id) = this.p.selected() {
                            this.do_action(id, Action::MoveToTrash, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &DeleteSelected, _, cx| {
                        if let Some(id) = this.p.selected() {
                            this.do_action(id, Action::DeletePermanently, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.move_selection(-1, cx)))
                    .on_action(
                        cx.listener(|this, _: &SelectDown, _, cx| this.move_selection(1, cx)),
                    )
                    .flex_1()
                    .relative()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("list")
                            .role(Role::List)
                            .aria_label(SharedString::from(format!(
                                "{}, {} items",
                                s.t("header-title"),
                                n
                            )))
                            .size_full()
                            .child(list.size_full())
                            .when_some(self.p.empty_text(), |d, t| d.child(self.empty_el(t, cx))),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .bottom_0()
                            .w(px(12.))
                            .child(Scrollbar::vertical(&self.scroll)),
                    ),
            )
    }

    fn details_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.c;
        let s = self.p.strings();
        let outer = self
            .panel()
            .id("details")
            .role(Role::Group)
            .aria_label("Download details")
            .w(px(if self.narrow { 288. } else { 348. }))
            .flex_none();
        let scroll = div()
            .id("details-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(20.))
            .pt(px(40.))
            .pb(px(20.))
            .flex()
            .flex_col()
            .gap(px(20.));
        let Some(d) = self.p.details(&self.view_ctx()) else {
            return outer.child(
                scroll.items_center().justify_center().child(
                    div()
                        .max_w(px(220.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(12.))
                        .text_center()
                        .text_size(px(14.))
                        .line_height(px(21.))
                        .text_color(c.ink_muted)
                        .child(icon("icons/mouse-pointer-click.svg", 28., c.line_strong))
                        .child(s.t("details-empty")),
                ),
            );
        };
        let body = self
            .details_content(scroll, &d, cx)
            .children(self.schedule_editor(cx));
        outer.child(body).child(self.details_actions(&d, cx))
    }

    fn details_content(
        &self,
        pane: Stateful<Div>,
        d: &DetailsVm,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let c = self.c;
        let s = self.p.strings();
        let id = d.id;
        let play = d.play.then(|| self.play_icon("details-play", id, None, cx));
        let early = d.play_early.map(|on| {
            self.play_early_tick("details-play-early", on, cx, move |t, _| {
                if let Some(key) = t.p.key_of(id).cloned() {
                    let _ = t.cmd_tx.send(Cmd::PlayEarly { key, on: !on });
                }
            })
        });
        pane.child(
            div()
                .flex()
                .items_start()
                .gap(px(12.))
                .child(self.tile(d.kind, 48.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .id("details-title")
                                .role(Role::Heading)
                                .aria_label(SharedString::from(d.title.clone()))
                                .text_size(px(15.))
                                .line_height(px(22.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(d.title.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(c.ink_muted)
                                .child(d.subtitle.clone()),
                        ),
                )
                .children(play),
        )
        .children(early)
        .when(!d.server_note.is_empty(), |x| {
            x.child(
                div()
                    .id("server-note")
                    .role(Role::Group)
                    .aria_label(SharedString::from(d.server_note.clone()))
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(theme::RADIUS_SM))
                    .bg(c.surface2)
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .child(d.server_note.clone()),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .when(!d.big.is_empty(), |x| {
                    x.child(
                        div()
                            .id("details-percent")
                            .aria_label(SharedString::from(d.big.clone()))
                            .text_size(px(36.))
                            .line_height(px(40.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(d.big.clone()),
                    )
                })
                .child(runs(&c, &d.state).text_size(px(13.)).line_height(px(18.)))
                .when(!d.publisher.is_empty(), |x| {
                    x.child(
                        sentence(&c, &d.publisher)
                            .id("details-publisher")
                            .aria_label(SharedString::from(
                                d.publisher
                                    .iter()
                                    .map(|r| r.text.as_str())
                                    .collect::<String>(),
                            ))
                            .text_size(px(13.))
                            .line_height(px(18.)),
                    )
                })
                .when(!d.parts_summary.is_empty(), |x| {
                    x.child(
                        div()
                            .text_size(px(13.))
                            .text_color(c.ink_muted)
                            .child(d.parts_summary.clone()),
                    )
                })
                .when(!d.segments.is_empty(), |x| {
                    x.child(div().mt(px(4.)).child(self.bar(&d.segments, 8., 3., false)))
                })
                .when(d.pieces.iter().any(|p| *p != Piece::Empty), |x| {
                    x.child(
                        div()
                            .mt(px(8.))
                            .text_size(px(13.))
                            .text_color(c.ink_muted)
                            .child(s.t("details-pieces-heading")),
                    )
                    .child(
                        div()
                            .id("pieces")
                            .role(Role::Image)
                            .aria_label(SharedString::from(d.pieces_label.clone()))
                            .flex()
                            .flex_wrap()
                            .gap(px(3.))
                            .mt(px(6.))
                            .children(d.pieces.iter().map(|p| {
                                let col = match p {
                                    Piece::Finished => c.accent,
                                    Piece::InFlight => with_opacity(c.accent, 0.45),
                                    Piece::Peer => c.peer,
                                    Piece::Empty => c.surface2,
                                };
                                div().size(px(8.)).rounded(px(2.)).bg(col)
                            })),
                    )
                }),
        )
        .child(self.card().gap(px(10.)).children(d.facts.iter().map(|f| {
            div()
                .flex()
                .gap(px(16.))
                .text_size(px(13.))
                .line_height(px(19.))
                .child(
                    div()
                        .w(px(92.))
                        .flex_none()
                        .text_color(c.ink_muted)
                        .child(f.label.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(f.mono, figure)
                        .text_color(c.tone(f.tone))
                        .child(f.value.clone()),
                )
        })))
        .when(!d.parts.is_empty(), |x| {
            x.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(c.ink_muted)
                            .child(s.t("details-parts-heading")),
                    )
                    .children(d.parts.iter().map(|p| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .child(p.label.clone())
                                    .child(figure(div()).child(p.percent.clone())),
                            )
                            .child(self.bar(
                                &[Segment {
                                    share: 1.0,
                                    fill: p.fill,
                                    who: p.who,
                                }],
                                4.,
                                0.,
                                false,
                            ))
                    })),
            )
        })
        .when_some(d.limits.as_ref().filter(|l| l.editable), |x, l| {
            x.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .text_size(px(14.))
                            .child(
                                div()
                                    .w(px(104.))
                                    .flex_none()
                                    .text_color(c.ink_muted)
                                    .child(l.down_label.clone()),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.limit_down)
                                        .aria_label(SharedString::from(l.down_label.clone())),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .text_size(px(14.))
                            .child(
                                div()
                                    .w(px(104.))
                                    .flex_none()
                                    .text_color(c.ink_muted)
                                    .child(l.up_label.clone()),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.limit_up)
                                        .aria_label(SharedString::from(l.up_label.clone())),
                                ),
                            ),
                    ),
            )
        })
        .when(!d.files.is_empty(), |x| x.child(self.files_list(d, cx)))
        .when(!d.hashes.is_empty(), |x| {
            x.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .children(d.hashes.iter().enumerate().map(|(i, h)| {
                        let full = h.full.clone();
                        div()
                            .id(("hash", i))
                            .role(Role::Group)
                            .aria_label(SharedString::from(format!("{}: {}", h.label, h.full)))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(c.ink_muted)
                                    .child(h.label.clone()),
                            )
                            .child(
                                div()
                                    .id(("hash-copy", i))
                                    .role(Role::Button)
                                    .aria_label(SharedString::from(format!(
                                        "{} {}",
                                        s.t("details-hash-copy"),
                                        h.label
                                    )))
                                    .cursor_pointer()
                                    .font_family(theme::FONT_MONO)
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(c.ink)
                                    .hover(|d| d.bg(c.surface2))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            full.clone(),
                                        ));
                                    }))
                                    .child(h.short.clone()),
                            )
                    })),
            )
        })
    }

    fn details_actions(&self, d: &DetailsVm, cx: &mut Context<Self>) -> Div {
        let s = self.p.strings();
        let id = d.id;
        div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .p(px(14.))
            .border_t_1()
            .border_color(self.c.line)
            .children(d.actions.iter().enumerate().map(|(i, a)| {
                let a = *a;
                let label = s.t(a.label_id());
                let eid = ("act", i);
                match a {
                    Action::Cancel => self
                        .text_button(eid, label, true, cx, move |t, _, cx| t.do_action(id, a, cx))
                        .into_any_element(),
                    _ => self
                        .icon_text_button(
                            eid,
                            action_icon(a),
                            label,
                            if i == 0 { Look::Tonal } else { Look::Plain },
                            cx,
                            move |t, _, cx| t.do_action(id, a, cx),
                        )
                        .into_any_element(),
                }
            }))
            .children(d.check_actions.iter().enumerate().map(|(i, a)| {
                let label = s.t(a.label_id());
                let a = a.clone();
                self.button(("check", i), label, false, cx, move |t, _, cx| {
                    t.do_check(id, &a, cx)
                })
            }))
            .child(self.button(
                "details-more",
                s.t("action-more"),
                false,
                cx,
                move |t, w, cx| {
                    let pos = w.mouse_position();
                    t.open_menu(id, pos, w, cx);
                },
            ))
    }

    fn dialog_shell(
        &self,
        title: String,
        body: AnyElement,
        width: f32,
    ) -> impl IntoElement + use<> {
        let c = self.c;
        let layers = if self.dark {
            shadows(&theme::SHADOW_OVERLAY_DARK)
        } else {
            shadows(&theme::SHADOW_OVERLAY_LIGHT)
        };
        div()
            .absolute()
            .inset_0()
            .child(div().absolute().inset_0().bg(c.scrim))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("dialog")
                            .role(Role::Dialog)
                            .aria_label(SharedString::from(title.clone()))
                            .key_context("NdmDialog")
                            .track_focus(&self.dialog_focus)
                            .w(px(width))
                            .max_h(px(self.window_h - 16.))
                            .overflow_y_scroll()
                            .px(px(32.))
                            .pt(px(28.))
                            .pb(px(24.))
                            .gap(px(24.))
                            .flex()
                            .flex_col()
                            .bg(c.surface1)
                            .text_color(c.ink)
                            .rounded(px(theme::RADIUS_MD))
                            .shadow(layers)
                            .child(
                                div()
                                    .id("dialog-title")
                                    .role(Role::Heading)
                                    .aria_label(SharedString::from(title.clone()))
                                    .text_size(px(20.))
                                    .line_height(px(28.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .child(body),
                    ),
            )
    }

    fn add_dialog(&self, a: &AddDialog, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.c;
        let s = self.p.strings();
        let hint = a.form.link_hint(s);
        let folder_hint = a.form.folder_hint(s, self.home.as_deref());
        let free = fs4::available_space(a.form.folder().trim())
            .ok()
            .map(|b| s.f("add-free-space", &[("size", format::size(b).into())]));
        let can = a.form.can_submit();
        // Elsewhere, the other device decides where it goes and when.
        let here = a.device.is_none();
        let busy = matches!(a.form.status(), ndm_view::FormStatus::Submitting);
        let has_files = a.form.picker().is_some();
        // A chosen file takes the place of the link.
        let from_file = a.form.torrent_file().is_some();
        // What the dialog needs beside the list.
        let more = if self.download_targets().is_empty() {
            0.
        } else {
            76.
        };
        let list_h = self.window_h - more - if from_file { 545. } else { 630. };
        let body = div()
            .flex()
            .flex_col()
            .gap(px(if has_files { 16. } else { 24. }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .when(!from_file, |d| {
                        d.child(
                            div()
                                .text_size(px(13.))
                                .text_color(c.ink_muted)
                                .child(s.t("add-link")),
                        )
                        .child(Input::new(&a.link).aria_label(s.t("add-link")))
                        .child(
                            div()
                                .min_h(px(18.))
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .when_some(hint, |d, h| {
                                    d.text_color(c.tone(h.run.tone)).child(h.run.text)
                                }),
                        )
                    })
                    .child(self.torrent_row(a, cx)),
            )
            .children(self.video_choice(a, cx))
            .children(self.download_on(a, cx))
            .when(here && !a.together && a.form.offers_play_early(), |d| {
                d.child(
                    self.play_early_tick("add-play-early", a.form.play_early(), cx, |t, _| {
                        if let Some(a) = &mut t.add {
                            a.form.toggle_play_early();
                        }
                    }),
                )
            })
            .when(has_files, |d| {
                d.child(self.file_picker(files::PickIn::Add, list_h.clamp(130., 480.), cx))
            })
            .when(here, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(c.ink_muted)
                                .child(s.t("add-folder")),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&a.folder).aria_label(s.t("add-folder"))),
                                )
                                .child(
                                    self.button(
                                        "choose-folder",
                                        s.t("add-folder-choose"),
                                        false,
                                        cx,
                                        |t, w, cx| t.choose_folder(w, cx),
                                    )
                                    .h(px(32.)),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .when_some(folder_hint.clone(), |d, h| {
                                    d.text_color(c.tone(h.run.tone)).child(h.run.text)
                                })
                                .when(folder_hint.is_none(), |d| {
                                    d.text_color(c.ink_muted).child(free.unwrap_or_default())
                                }),
                        ),
                )
                .child(self.when_section(automation::SchedTarget::Add, cx))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(self.text_button(
                        "add-cancel",
                        s.t("add-cancel"),
                        false,
                        cx,
                        |t, w, cx| t.close_dialogs(w, cx),
                    ))
                    .child({
                        let b = self.button(
                            "add-submit",
                            if busy {
                                s.t("add-adding")
                            } else {
                                s.t("add-submit")
                            },
                            true,
                            cx,
                            |t, w, cx| t.submit_add(w, cx),
                        );
                        if can { b } else { b.opacity(0.45) }
                    }),
            );
        let width = if has_files { 680. } else { 560. };
        self.dialog_shell(s.t("add-title"), body.into_any_element(), width)
    }

    /// "Download on": this device or one of the others that take downloads now.
    fn download_on(&self, a: &AddDialog, cx: &mut Context<Self>) -> Option<Div> {
        let targets = self.download_targets();
        if targets.is_empty() && a.device.is_none() {
            return None;
        }
        let s = self.p.strings();
        let mut all = vec![(None, false, s.t("add-device-this"))];
        let offer = a.form.offers_all_devices();
        if offer {
            all.push((None, true, s.t("add-device-all")));
        }
        all.extend(targets.into_iter().map(|d| (Some(d.id), false, d.name)));
        let chosen = a.device.as_ref().map(|(id, _)| id);
        let together = a.together && offer;
        let chips = all.into_iter().enumerate().map(|(i, (id, every, name))| {
            let on = id.as_ref() == chosen && every == together;
            self.chip(("add-on", i), Role::RadioButton, name.clone(), on)
                .on_click(cx.listener(move |t, _, _, cx| {
                    if let Some(a) = &mut t.add {
                        a.device = id.clone().map(|id| (id, name.clone()));
                        a.together = every;
                    }
                    cx.notify();
                }))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(self.field_label(s.t("add-device")))
                .child(div().flex().flex_wrap().gap(px(8.)).children(chips))
                .when(together, |d| {
                    d.child(self.help_text(s.t("add-device-all-help")))
                }),
        )
    }

    /// A video in pieces: its name, its length and the qualities to choose from.
    fn video_choice(&self, a: &AddDialog, cx: &mut Context<Self>) -> Option<Div> {
        let VideoLook::Ready(video) = a.form.video() else {
            return None;
        };
        let s = self.p.strings();
        let c = self.c;
        let name = video
            .name()
            .map_or_else(|| s.t("video-name"), str::to_owned);
        let length = (video.seconds() > 0).then(|| {
            let length = ndm_view::video::length_text(video.seconds());
            s.f("video-length", &[("length", length.into())])
        });
        let chips = video.rows(s).into_iter().enumerate().map(|(i, q)| {
            let text = match q.size {
                Some(size) => format!("{} \u{b7} {size}", q.label),
                None => q.label,
            };
            self.chip(("video-quality", i), Role::RadioButton, text, q.chosen)
                .on_click(cx.listener(move |t, _, _, cx| {
                    if let Some(a) = &mut t.add {
                        a.form.choose_quality(i);
                    }
                    cx.notify();
                }))
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().text_size(px(15.)).text_color(c.ink).child(name))
                .children(length.map(|l| self.help_text(l)))
                .child(self.field_label(s.t("video-quality")))
                .child(div().flex().flex_wrap().gap(px(8.)).children(chips)),
        )
    }

    /// "Choose .torrent file" and, for a magnet link, "Show files".
    fn torrent_row(&self, a: &AddDialog, cx: &mut Context<Self>) -> Div {
        let s = self.p.strings();
        let c = self.c;
        let chosen = a.form.torrent_file_name();
        let magnet = chosen.is_none() && a.form.is_torrent();
        let can_show = magnet && matches!(a.form.preview(), Preview::None | Preview::Failed(_));
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(self.button(
                "choose-torrent",
                s.t("add-torrent-choose"),
                false,
                cx,
                |t, w, cx| t.choose_torrent_file(w, cx),
            ))
            .when_some(chosen, |d, name| {
                d.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.))
                        .text_color(c.ink_muted)
                        .child(name),
                )
                .child(self.text_button(
                    "torrent-clear",
                    s.t("add-torrent-clear"),
                    false,
                    cx,
                    |t, _, cx| {
                        if let Some(a) = &mut t.add {
                            a.form.clear_torrent_file();
                        }
                        // The link counts again.
                        t.ask_video(cx);
                        cx.notify();
                    },
                ))
            })
            .when(can_show, |d| {
                d.child(self.button(
                    "show-files",
                    s.t("add-torrent-show-files"),
                    false,
                    cx,
                    |t, _, cx| t.request_preview(cx),
                ))
            })
    }

    /// A checkbox: a 16 px box, filled with a check mark when ticked.
    fn checkbox(&self, id: impl Into<ElementId>, on: bool, label: String) -> Stateful<Div> {
        let c = self.c;
        div()
            .id(id)
            .role(Role::CheckBox)
            .aria_label(SharedString::from(label))
            .size(px(16.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(if on { c.accent } else { c.line_strong })
            .when(on, |d| d.bg(c.accent).text_color(c.on_accent))
            .text_size(px(11.))
            .child(if on { "\u{2713}" } else { "" })
    }

    fn confirm_dialog(&self, conf: &Confirm, cx: &mut Context<Self>) -> AnyElement {
        let c = self.c;
        let s = self.p.strings();
        let (id, delete_file) = match conf {
            Confirm::Remove(id) => (*id, false),
            Confirm::DeleteFile(id) => (*id, true),
            Confirm::ClearHistory(keys) => return self.clear_history_dialog(keys.clone(), cx),
            Confirm::Device { id, name, this } => {
                return self.remove_device_dialog(id, name, *this, cx);
            }
            Confirm::Pause(id) => return self.pause_dialog(*id, cx),
        };
        let (name, done) = self
            .p
            .job(id)
            .map(|j| {
                (
                    j.name().to_owned(),
                    matches!(j.input.state, ndm_view::StateInput::Done),
                )
            })
            .unwrap_or_default();
        let body_text = s.f(
            match (delete_file, done) {
                (false, true) => "confirm-remove-done",
                (false, false) => "confirm-remove-unfinished",
                (true, true) => "confirm-delete-done",
                (true, false) => "confirm-delete-unfinished",
            },
            &[("name", name.into())],
        );
        let (title_id, yes_id, no_id) = if delete_file {
            (
                "confirm-delete-title",
                "confirm-delete-yes",
                "confirm-delete-no",
            )
        } else {
            (
                "confirm-remove-title",
                "confirm-remove-yes",
                "confirm-remove-no",
            )
        };
        let body = div()
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(
                div()
                    .text_size(px(15.))
                    .text_color(c.ink_muted)
                    .child(body_text),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        self.text_button("confirm-no", s.t(no_id), false, cx, |t, w, cx| {
                            t.close_dialogs(w, cx)
                        }),
                    )
                    .child(self.icon_text_button(
                        "confirm-yes",
                        None,
                        s.t(yes_id),
                        // Deleting for good is one of the few places `danger` fills a button.
                        if delete_file {
                            Look::Danger
                        } else {
                            Look::Primary
                        },
                        cx,
                        move |t, w, cx| {
                            if delete_file {
                                t.confirm_delete_file(id, w, cx);
                            } else {
                                t.confirm_remove(id, w, cx);
                            }
                        },
                    )),
            );
        self.dialog_shell(s.t(title_id), body.into_any_element(), 440.)
            .into_any_element()
    }

    fn pause_dialog(&self, id: RowId, cx: &mut Context<Self>) -> AnyElement {
        let c = self.c;
        let s = self.p.strings();
        let (name, done) = self
            .p
            .job(id)
            .map(|j| (j.name().to_owned(), j.input.bytes_done))
            .unwrap_or_default();
        let text = s.f(
            "confirm-pause-body",
            &[("name", name.into()), ("size", format::size(done).into())],
        );
        let body = div()
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(div().text_size(px(15.)).text_color(c.ink_muted).child(text))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(self.text_button(
                        "pause-anyway",
                        s.t("confirm-pause-yes"),
                        true,
                        cx,
                        move |t, w, cx| {
                            if let Some(key) = t.p.key_of(id).cloned() {
                                let _ = t.cmd_tx.send(Cmd::Pause(vec![key]));
                            }
                            t.close_dialogs(w, cx);
                        },
                    ))
                    .child(self.button(
                        "pause-keep",
                        s.t("confirm-pause-no"),
                        true,
                        cx,
                        |t, w, cx| t.close_dialogs(w, cx),
                    )),
            );
        self.dialog_shell(s.t("confirm-pause-title"), body.into_any_element(), 440.)
            .into_any_element()
    }

    fn confirm_remove(&mut self, id: RowId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.p.key_of(id).cloned() {
            let _ = self.cmd_tx.send(Cmd::Delete {
                key,
                mode: DeleteMode::ListOnly,
            });
        }
        self.close_dialogs(window, cx);
    }

    fn confirm_delete_file(&mut self, id: RowId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.p.key_of(id).cloned() {
            let _ = self.cmd_tx.send(Cmd::Delete {
                key,
                mode: DeleteMode::Permanent,
            });
        }
        self.close_dialogs(window, cx);
    }
}

impl Render for NdmApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.c;
        self.window_h = f32::from(window.viewport_size().height);
        self.narrow = f32::from(window.viewport_size().width) < 1140.;
        self.sync_limit_inputs(window, cx);
        if self.page == Page::Settings {
            self.sync_settings_inputs(window, cx);
        }
        self.take_link(window, cx);
        self.sync_job_sched(window, cx);
        // Open the add dialog / focus the list once the window exists (start-up flags).
        if let Some(url) = self.opts.open_add.take() {
            let pre = (!url.is_empty()).then_some(url);
            self.open_add(pre, window, cx);
            if let Some(f) = self.opts.torrent_file.take() {
                if let Some(a) = &mut self.add {
                    a.form.set_torrent_file(f);
                }
                self.request_preview(cx);
            }
        }
        if std::mem::take(&mut self.opts.automation) {
            self.open_automation(window, cx);
        }
        match self.opts.page.take().as_deref() {
            Some("settings") => self.open_settings(window, cx),
            Some("history") => self.open_history(window, cx),
            Some("devices") => self.open_devices(window, cx),
            Some("automation") => self.open_automation(window, cx),
            _ => {}
        }
        if (self.confirm.is_some() || self.menu.is_some())
            && !self.dialog_focus.contains_focused(window, cx)
        {
            window.focus(&self.dialog_focus, cx);
        }
        let dialog: Option<AnyElement> = if let Some(d) = self.device_dialog(cx) {
            Some(d)
        } else if let Some(a) = &self.add {
            Some(self.add_dialog(a, cx).into_any_element())
        } else if let Some(p) = &self.pick {
            Some(self.pick_dialog(p, cx))
        } else {
            self.confirm
                .as_ref()
                .map(|conf| self.confirm_dialog(conf, cx).into_any_element())
        };
        // Start-up test flags (`--menu N`, `--delete-file N`, `--trash N`).
        if self.selected_once
            && let Some(id) = self.p.selected()
        {
            if let Some(n) = self.opts.menu.take() {
                let vw = f32::from(window.viewport_size().width);
                let pos = point(px(vw - 348. - 46.), px(150. + n as f32 * ROW_H + 14.));
                self.open_menu(id, pos, window, cx);
            }
            if self.opts.delete_file.take().is_some() {
                self.do_action(id, Action::DeletePermanently, cx);
            }
            if self.opts.trash.take().is_some() {
                self.do_action(id, Action::MoveToTrash, cx);
            }
        }
        let menu: Option<AnyElement> = self
            .menu
            .as_ref()
            .map(|m| self.menu_el(m, window, cx).into_any_element());
        div()
            .id("app")
            .key_context("NdmApp")
            .size_full()
            .relative()
            .flex()
            .flex_row()
            .gap(px(8.))
            .py(px(8.))
            .pr(px(8.))
            .bg(c.surface0)
            .text_color(c.ink)
            .font_family(theme::FONT_SANS)
            .text_size(px(15.))
            .on_action(
                cx.listener(|this, _: &AddDownload, window, cx| this.open_add(None, window, cx)),
            )
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.search.update(cx, |s, cx| s.focus(window, cx));
            }))
            .on_action(cx.listener(|this, _: &UndoDelete, _, cx| this.undo_delete(cx)))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                if this.menu.is_some() {
                    this.menu_key(key, window, cx);
                } else if key == "escape" && this.close_device_dialogs(cx) {
                    // That was all.
                } else if key == "escape"
                    && (this.add.is_some() || this.confirm.is_some() || this.pick.is_some())
                {
                    this.close_dialogs(window, cx);
                } else if key == "enter" {
                    match this.confirm.as_ref() {
                        Some(Confirm::Remove(id)) => {
                            let id = *id;
                            this.confirm_remove(id, window, cx);
                        }
                        // Enter keeps the file; deleting needs a click or Ctrl/Cmd+Enter.
                        Some(Confirm::DeleteFile(id)) => {
                            let id = *id;
                            if ev.keystroke.modifiers.secondary(cx) {
                                this.confirm_delete_file(id, window, cx);
                            } else {
                                this.close_dialogs(window, cx);
                            }
                        }
                        Some(
                            Confirm::ClearHistory(_) | Confirm::Pause(_) | Confirm::Device { .. },
                        ) => {
                            this.close_dialogs(window, cx);
                        }
                        None => {}
                    }
                }
            }))
            .child(self.sidebar(cx))
            .children(match self.page {
                Page::List => vec![
                    self.main_pane(cx).into_any_element(),
                    self.details_pane(cx).into_any_element(),
                ],
                Page::Automation => vec![self.automation_pane(cx).into_any_element()],
                Page::History => vec![self.history_pane(cx).into_any_element()],
                Page::Devices => vec![self.devices_pane(cx).into_any_element()],
                Page::Settings => vec![self.settings_pane(cx).into_any_element()],
            })
            .children(dialog)
            .children(menu)
            .child(self.title_bar())
    }
}
