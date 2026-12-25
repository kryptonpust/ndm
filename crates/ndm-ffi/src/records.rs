//! What crosses the border: `ndm-view`'s view-models as UniFFI records. No logic here
//! beyond renaming; words, numbers and choices come from `ndm-view`.

use ndm_view as v;

/// `ndm_view::Tone`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Tone {
    Muted,
    Normal,
    Peer,
    Ok,
    Warn,
    Danger,
}

impl From<v::Tone> for Tone {
    fn from(t: v::Tone) -> Self {
        match t {
            v::Tone::Muted => Tone::Muted,
            v::Tone::Normal => Tone::Normal,
            v::Tone::Peer => Tone::Peer,
            v::Tone::Ok => Tone::Ok,
            v::Tone::Warn => Tone::Warn,
            v::Tone::Danger => Tone::Danger,
        }
    }
}

/// Words in one colour.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Run {
    pub text: String,
    pub tone: Tone,
}

impl From<&v::Run> for Run {
    fn from(r: &v::Run) -> Self {
        Run {
            text: r.text.clone(),
            tone: r.tone.into(),
        }
    }
}

pub(crate) fn runs(r: &[v::Run]) -> Vec<Run> {
    r.iter().map(Run::from).collect()
}

/// `ndm_view::FileKind`: icon and colour of a file's tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FileKind {
    Video,
    Audio,
    Image,
    Document,
    Archive,
    Disc,
    App,
    Model,
    Folder,
    Other,
}

impl From<v::FileKind> for FileKind {
    fn from(k: v::FileKind) -> Self {
        match k {
            v::FileKind::Video => FileKind::Video,
            v::FileKind::Audio => FileKind::Audio,
            v::FileKind::Image => FileKind::Image,
            v::FileKind::Document => FileKind::Document,
            v::FileKind::Archive => FileKind::Archive,
            v::FileKind::Disc => FileKind::Disc,
            v::FileKind::App => FileKind::App,
            v::FileKind::Model => FileKind::Model,
            v::FileKind::Folder => FileKind::Folder,
            v::FileKind::Other => FileKind::Other,
        }
    }
}

/// Whose bytes a bar segment shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Who {
    This,
    Peer,
    Waiting,
}

impl From<v::Who> for Who {
    fn from(w: v::Who) -> Self {
        match w {
            v::Who::This => Who::This,
            v::Who::Peer => Who::Peer,
            v::Who::Waiting => Who::Waiting,
        }
    }
}

/// One segment of the progress bar.
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct Segment {
    pub share: f32,
    pub fill: f32,
    pub who: Who,
}

pub(crate) fn segments(s: &[v::Segment]) -> Vec<Segment> {
    s.iter()
        .map(|s| Segment {
            share: s.share,
            fill: s.fill,
            who: s.who.into(),
        })
        .collect()
}

/// What a person can do with a download. `Open` and `Share` are the phone's own; the
/// rest is `ndm_view::Action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Action {
    Open,
    Share,
    Play,
    Pause,
    Resume,
    StartNow,
    Cancel,
    Remove,
    ShowInFolder,
    TryAgain,
    MoveToTrash,
    DeletePermanently,
    UseAllDevices,
    OnlyThisDevice,
}

impl From<v::Action> for Action {
    fn from(a: v::Action) -> Self {
        match a {
            v::Action::Play => Action::Play,
            v::Action::Pause => Action::Pause,
            v::Action::Resume => Action::Resume,
            v::Action::StartNow => Action::StartNow,
            v::Action::Cancel => Action::Cancel,
            v::Action::Remove => Action::Remove,
            v::Action::ShowInFolder => Action::ShowInFolder,
            v::Action::TryAgain => Action::TryAgain,
            v::Action::MoveToTrash => Action::MoveToTrash,
            v::Action::DeletePermanently => Action::DeletePermanently,
            v::Action::UseAllDevices => Action::UseAllDevices,
            v::Action::OnlyThisDevice => Action::OnlyThisDevice,
        }
    }
}

/// An action with its words.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ActionItem {
    pub action: Action,
    pub label: String,
    pub danger: bool,
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct Row {
    pub id: u64,
    pub key: String,
    pub name: String,
    pub kind: FileKind,
    pub secondary: Vec<Run>,
    pub figure: String,
    pub speed: String,
    pub percent: String,
    pub segments: Vec<Segment>,
    pub show_bar: bool,
    /// Bytes are moving: the bar is in the accent colour.
    pub moving: bool,
    pub toggle: Option<ActionItem>,
    pub play: bool,
    pub menu: Vec<ActionItem>,
    pub fix: Option<ActionItem>,
    /// For TalkBack.
    pub label: String,
}

/// `ndm_view::Filter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Filter {
    All,
    Downloading,
    Waiting,
    Paused,
    Failed,
    Done,
}

impl From<v::Filter> for Filter {
    fn from(f: v::Filter) -> Self {
        match f {
            v::Filter::All => Filter::All,
            v::Filter::Downloading => Filter::Downloading,
            v::Filter::Waiting => Filter::Waiting,
            v::Filter::Paused => Filter::Paused,
            v::Filter::Failed => Filter::Failed,
            v::Filter::Done => Filter::Done,
        }
    }
}

impl From<Filter> for v::Filter {
    fn from(f: Filter) -> Self {
        match f {
            Filter::All => v::Filter::All,
            Filter::Downloading => v::Filter::Downloading,
            Filter::Waiting => v::Filter::Waiting,
            Filter::Paused => v::Filter::Paused,
            Filter::Failed => v::Filter::Failed,
            Filter::Done => v::Filter::Done,
        }
    }
}

/// A filter chip.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FilterChip {
    pub filter: Filter,
    pub label: String,
    pub count: u64,
    pub count_text: String,
    pub selected: bool,
}

/// "Pause all" / "Resume all".
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Bulk {
    pub resume: bool,
    pub label: String,
    pub disabled: bool,
}

/// An empty list, in words.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Empty {
    pub title: String,
    pub text: String,
    /// There is nothing at all yet (not just nothing in this filter).
    pub first: bool,
}

/// The parts of the downloads screen around the list.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Header {
    pub summary: String,
    pub active: u32,
    pub filters: Vec<FilterChip>,
    pub bulk: Bulk,
    pub empty: Option<Empty>,
}

/// What changed on the downloads screen since the last update.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ListUpdate {
    pub header: Header,
    /// The visible rows in order, when that changed.
    pub ids: Option<Vec<u64>>,
    /// Rows that are new or look different.
    pub changed: Vec<Row>,
}

/// Speed now and over the last minute.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct Speed {
    pub now: String,
    pub peak: String,
    /// One column per second, 0..=1 of the peak, the newest last.
    pub bars: Vec<f32>,
}

/// What the system needs to know to keep the process alive and to show a notification.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct Activity {
    /// Downloads that run, wait in line or are being saved.
    pub active: u32,
    /// "2 downloading · 14 MB/s in total".
    pub summary: String,
    /// The only active download, if there is exactly one.
    pub only: Option<ActiveJob>,
    /// All paused, and nothing active: what the notification offers to resume.
    pub paused: Option<ActiveJob>,
    /// Bytes still to come of all active downloads (0: unknown), for the job scheduler.
    pub bytes_left: u64,
    pub wake: WakePlan,
    /// Files are being copied from another device.
    pub mesh_transfer: bool,
    /// The core is stopped ([`crate::Core::stop`]) with downloads left to do.
    pub stopped_with_work: bool,
}

/// One download as the notification shows it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ActiveJob {
    pub id: u64,
    pub key: String,
    pub name: String,
    /// "18.4 of 42.5 GB · 6 min left".
    pub text: String,
    /// 0..=1000; `None` while the size is unknown.
    pub permille: Option<u32>,
    pub can_pause: bool,
}

/// What downloads that wait are waiting for: when to wake the app.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct WakePlan {
    /// Some wait for an unmetered network (and nothing else).
    pub unmetered: bool,
    /// Some wait for the charger (and nothing else).
    pub charging: bool,
    /// The next start time, unix ms.
    pub at_ms: Option<i64>,
}

/// Something to announce.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Notice {
    pub ok: bool,
    pub title: String,
    pub text: String,
}

/// Label and value.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Fact {
    pub label: String,
    pub value: String,
    pub tone: Tone,
    pub mono: bool,
}

/// One part's own bar.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PartBar {
    pub label: String,
    pub percent: String,
    pub fill: f32,
    pub who: Who,
}

/// A cell of the piece map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Piece {
    Finished,
    InFlight,
    Peer,
    Empty,
}

/// One file of a torrent.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FileLine {
    pub index: u32,
    pub name: String,
    pub size: String,
    pub percent: String,
    pub fill: f32,
    pub first: bool,
    pub playable: bool,
}

/// A digest, shortened, with the whole of it to copy.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HashLine {
    pub label: String,
    pub short: String,
    pub full: String,
}

/// The speed limits of a torrent.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Limits {
    pub down_label: String,
    pub up_label: String,
    pub down: String,
    pub up: String,
    pub placeholder: String,
    pub editable: bool,
}

/// The details screen.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct Details {
    pub id: u64,
    pub key: String,
    pub title: String,
    pub kind: FileKind,
    pub subtitle: String,
    pub big: String,
    pub state: Vec<Run>,
    pub moving: bool,
    pub parts_summary: String,
    pub segments: Vec<Segment>,
    pub parts: Vec<PartBar>,
    pub pieces: Vec<Piece>,
    pub pieces_label: String,
    pub facts: Vec<Fact>,
    pub hashes: Vec<HashLine>,
    pub play: bool,
    pub play_early: Option<bool>,
    pub server_note: String,
    pub actions: Vec<ActionItem>,
    pub menu: Vec<ActionItem>,
    pub publisher: Vec<Run>,
    pub files: Vec<FileLine>,
    pub files_more: String,
    pub files_button: Option<String>,
    pub files_summary: String,
    pub limits: Option<Limits>,
}

/// `ndm_view::HistoryFilter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum HistoryFilter {
    All,
    Done,
    Failed,
    Cancelled,
}

impl From<HistoryFilter> for v::HistoryFilter {
    fn from(f: HistoryFilter) -> Self {
        match f {
            HistoryFilter::All => v::HistoryFilter::All,
            HistoryFilter::Done => v::HistoryFilter::Done,
            HistoryFilter::Failed => v::HistoryFilter::Failed,
            HistoryFilter::Cancelled => v::HistoryFilter::Cancelled,
        }
    }
}

impl From<v::HistoryFilter> for HistoryFilter {
    fn from(f: v::HistoryFilter) -> Self {
        match f {
            v::HistoryFilter::All => HistoryFilter::All,
            v::HistoryFilter::Done => HistoryFilter::Done,
            v::HistoryFilter::Failed => HistoryFilter::Failed,
            v::HistoryFilter::Cancelled => HistoryFilter::Cancelled,
        }
    }
}

/// How a download ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Outcome {
    Done,
    Failed,
    Cancelled,
}

/// What a history entry offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum HistoryAction {
    Open,
    ShowInFolder,
    CopyLink,
    DownloadAgain,
    Remove,
}

/// One button of a history entry.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HistoryItem {
    pub action: HistoryAction,
    pub label: String,
}

/// One history entry.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HistoryRow {
    pub id: u64,
    pub key: String,
    pub name: String,
    pub kind: FileKind,
    pub detail: String,
    pub outcome: Outcome,
    pub outcome_text: String,
    pub actions: Vec<HistoryItem>,
    pub link: String,
}

/// One day of history.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HistoryDay {
    pub title: String,
    pub rows: Vec<HistoryRow>,
}

/// A history chip.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HistoryChip {
    pub filter: HistoryFilter,
    pub label: String,
    pub selected: bool,
}

/// The history screen.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct History {
    pub chips: Vec<HistoryChip>,
    pub days: Vec<HistoryDay>,
    pub total: u32,
    pub empty: Option<Empty>,
}

/// A question to ask before an action is carried out.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Confirm {
    pub title: String,
    pub body: String,
    pub yes: String,
    pub no: String,
    pub danger: bool,
}

/// A file or address for another app.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OpenTarget {
    /// `content://...`, or `http://127.0.0.1/...` for a file that is still arriving.
    pub uri: String,
    pub name: String,
    /// Known for video and audio only.
    pub mime: Option<String>,
}

/// What came of an action.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ActResult {
    /// Done, nothing to add.
    Ok,
    /// Ask this, then call again with `confirmed`.
    Ask { confirm: Confirm },
    /// Say this.
    Say { text: String },
    /// Hand this to a viewer or player.
    Open { target: OpenTarget },
    /// Offer these files to other apps.
    Share { targets: Vec<OpenTarget> },
    /// Show this folder (empty: the phone's Downloads).
    Folder { tree_uri: String },
    /// In the trash; offer Undo, then call `finish_trash`.
    Trashed { key: String, text: String },
}

/// A switch of the settings screen.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Toggle {
    pub id: String,
    pub label: String,
    pub help: Option<String>,
    pub on: bool,
}

/// A number field of the settings screen.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Field {
    pub id: String,
    pub label: String,
    pub help: String,
    pub text: String,
    pub placeholder: String,
}

/// The settings screen.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Settings {
    pub folder: String,
    pub custom_folder: bool,
    pub fields: Vec<Field>,
    pub conditions: Vec<Toggle>,
    pub checks: Vec<Toggle>,
    pub upload: Field,
    pub port_note: String,
    pub version_line: String,
    pub licence: String,
}

/// A torrent file list to choose from.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Pick {
    pub rows: Vec<PickLine>,
    pub summary: String,
    pub searching: bool,
    pub can_save: bool,
    /// "Save" or "Download".
    pub save_label: String,
    /// Files of a web page, each a download of its own: none can come "first".
    pub web: bool,
}

/// How much of a folder is ticked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Check {
    None,
    Some,
    All,
}

/// One line of the file list.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PickLine {
    Folder {
        path: String,
        check: Check,
        first: bool,
        summary: String,
    },
    File {
        index: u32,
        name: String,
        kind: FileKind,
        size: String,
        selected: bool,
        first: bool,
        there: bool,
        indent: bool,
    },
}

pub(crate) fn pick(p: &v::Picker, s: &v::Strings, can_save: bool, save_label: String) -> Pick {
    Pick {
        rows: p
            .rows(s)
            .into_iter()
            .map(|r| match r {
                v::PickRow::Folder {
                    path,
                    check,
                    first,
                    summary,
                } => PickLine::Folder {
                    path,
                    check: match check {
                        v::Check::None => Check::None,
                        v::Check::Some => Check::Some,
                        v::Check::All => Check::All,
                    },
                    first,
                    summary,
                },
                v::PickRow::File {
                    index,
                    name,
                    size,
                    selected,
                    first,
                    there,
                    indent,
                } => PickLine::File {
                    index,
                    kind: v::FileKind::of(&name).into(),
                    name,
                    size,
                    selected,
                    first,
                    there,
                    indent,
                },
            })
            .collect(),
        summary: p.summary(s),
        searching: p.is_searching(),
        can_save,
        save_label,
        web: false,
    }
}

/// When a new download starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum When {
    Now,
    At,
}

/// Where the file list of the torrent in the add sheet stands.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FileList {
    /// Not a torrent, or nobody asked.
    None,
    Loading,
    Failed,
    Ready {
        name: String,
        pick: Pick,
    },
}

/// What is known about the link being a web page.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PageState {
    /// Nothing to say: a file, or not looked at.
    None,
    /// It may be a page: call `begin_look`, then `look`.
    Ask,
    Looking {
        /// At a video sent in pieces, not at a page.
        video: bool,
    },
    /// A page without files.
    Empty,
    Failed {
        reason: String,
    },
    /// Its files are in `files`; so many pictures are left out.
    Listed {
        pictures: u32,
    },
    /// A video sent in pieces, and the qualities to choose from, best first.
    Video {
        name: String,
        /// Playing time.
        length: String,
        qualities: Vec<VideoQuality>,
    },
    /// A video that cannot be taken, and why.
    NoVideo {
        reason: String,
    },
}

/// One quality of a video.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct VideoQuality {
    pub label: String,
    /// About how large, if that can be told.
    pub size: Option<String>,
    pub chosen: bool,
}

/// The add sheet.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AddForm {
    pub page: PageState,
    pub link: String,
    /// Name of the chosen `.torrent` file.
    pub torrent_file: Option<String>,
    pub hint: Option<Run>,
    /// Kind of the file the link names; `None` while there is no valid link.
    pub kind: Option<FileKind>,
    pub folder: String,
    pub custom_folder: bool,
    /// Where it can run; empty while no other device is paired.
    pub places: Vec<Place>,
    /// The chosen place (`None`: this phone).
    pub place: Option<String>,
    /// The file is for this phone, alone or with help: folder and schedule are its own.
    pub here: bool,
    /// All devices together.
    pub together: bool,
    pub files: FileList,
    /// Offer "Show files" (a magnet link nobody asked about yet).
    pub can_show_files: bool,
    pub offers_play_early: bool,
    pub play_early: bool,
    pub when: When,
    pub at_text: String,
    pub unmetered: bool,
    pub on_power: bool,
    pub can_submit: bool,
    pub submitting: bool,
}

/// The answer to the add sheet's button.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Submitted {
    pub added: bool,
    /// What to say (an existing download was found), if anything.
    pub note: Option<String>,
    pub form: AddForm,
}

/// `ndm_proto::Role`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Role {
    Admin,
    Member,
    ReceiveOnly,
}

/// One of the person's devices.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub this: bool,
    pub online: bool,
    pub status: String,
    pub role: Role,
    pub role_label: String,
    pub phone: bool,
    pub takes_downloads: bool,
}

/// The pairing dialog.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Pairing {
    pub title: String,
    pub text: String,
    pub code: Option<String>,
    pub seconds_left: Option<u64>,
    pub digits: Option<String>,
    pub asks: bool,
    pub over: bool,
    pub failed: bool,
    /// This phone lets the other in (else it is the one joining).
    pub offering: bool,
}

/// A download on another device.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct RemoteRow {
    pub device: String,
    pub key: String,
    pub name: String,
    pub kind: FileKind,
    pub detail: String,
    pub percent: String,
    pub fill: Option<f32>,
    /// `true`: can be paused; `false`: can be resumed.
    pub pause: Option<bool>,
    /// Bytes are moving (not waiting or paused).
    pub moving: bool,
    /// Running, waiting or paused on a device that is there: listed with this phone's own.
    pub unfinished: bool,
    pub can_copy: bool,
    pub copying: bool,
    pub copied: bool,
}

/// The Devices screen.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct Devices {
    pub paired: bool,
    /// Another device is in this phone's group. `None`: cannot be told now (the mesh is not
    /// up, or its keys cannot be opened). Unlike `paired`, false when only this phone is left.
    pub linked: Option<bool>,
    pub removed: bool,
    pub can_manage: bool,
    pub devices: Vec<Device>,
    pub pairing: Option<Pairing>,
    pub downloads: Vec<RemoteRow>,
    /// Others may start downloads here.
    pub accept: bool,
    /// It helps the others with their downloads.
    pub help: bool,
    /// The line under that switch.
    pub help_line: String,
    /// Why it does not help right now although the switch is on: warnings to show.
    pub help_notes: Vec<String>,
    /// Why nothing works until this phone is disconnected (its keys cannot be opened).
    pub trouble: Option<String>,
}

/// A choice of "Download on".
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Place {
    /// `None`: this phone. All devices together have an id of their own.
    pub id: Option<String>,
    /// All devices together.
    pub all: bool,
    pub name: String,
    pub status: String,
    pub phone: bool,
    /// It can take a download now.
    pub available: bool,
}
