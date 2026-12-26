//! # ndm-view
//!
//! Presentation logic shared by the NDM apps (architecture §5.5): events in,
//! view-models out. It knows nothing about GPUI, Compose, sockets or threads,
//! and never reads a clock: "now" and the time zone are passed in (`ViewCtx`,
//! [`Coalescer`] methods), so everything is reproducible and unit-testable.
//!
//! ```
//! use ndm_view::{Presenter, ViewCtx};
//! let p = Presenter::new();
//! assert_eq!(p.visible_len(), 0);
//! assert_eq!(p.summary(), "Nothing is downloading");
//! assert!(p.details(&ViewCtx::default()).is_none());
//! ```
//!
//! Data flow: the app turns daemon snapshots/events into [`Input`]s (feature
//! `wire` does it for `ndm-proto` types), optionally passes them through a
//! [`Coalescer`] (4 Hz), and feeds them to a [`Presenter`], which answers
//! with [`RowVm`], [`DetailsVm`], filter counts, header text and notices.

#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod coalesce;
pub mod details;
#[cfg(feature = "wire")]
pub mod devices;
pub mod form;
pub mod format;
pub mod history;
pub mod input;
pub mod job;
pub mod kind;
pub mod model;
pub mod picker;
pub mod presenter;
pub mod row;
pub mod schedule;
pub mod segments;
pub mod settings;
pub mod strings;
pub mod text;
pub mod update;
pub mod video;
#[cfg(feature = "wire")]
pub mod wire;

pub use coalesce::Coalescer;
pub use details::{CheckAction, DetailsVm, Fact, FileVm, HashVm, LimitsVm, PartBar, picker_of};
#[cfg(feature = "wire")]
pub use devices::{
    DeviceVm, DevicesVm, HelpState, PairVm, RemoteRowVm, devices_vm, has_other_devices, help_line,
    help_notes, own_help_notes, pair_vm, remote_rows, role_label,
};
pub use form::{
    AddForm, AddRequest, FormStatus, LinkError, Preview, VideoChoice, VideoLook, clipboard_link,
    parse_link,
};
pub use history::{
    HistoryAction, HistoryFilter, HistoryGroup, HistoryRow, HistoryVm, Outcome, history_vm,
};
pub use input::{
    Change, FailClass, Helpers, Input, JobInput, JobKey, PartInput, ProgressInput, PublisherInput,
    ReceiptInput, StateInput, TogetherInput, TorrentFileInput, TorrentInput, TorrentLiveInput,
};
pub use job::{Filter, Job, RowId};
pub use kind::FileKind;
pub use model::ListModel;
pub use picker::{Check, PickFile, PickRow, Picker};
pub use presenter::{Bulk, BulkVm, Connection, FilterVm, Notice, Presenter};
pub use row::{Action, RowVm, Run, Tone, ViewCtx};
pub use schedule::{
    AutomationInput, AutomationVm, DaysPreset, LineVm, NewWindowRequest, Schedule, ScheduleRequest,
    WatchInput, When, WindowForm, WindowInput,
};
pub use segments::{Piece, Segment, Who};
pub use settings::{
    BrowserInput, BrowserState, ChannelVm, LinksInput, SeedMode, SettingsInput, SettingsVm,
    StepsVm, System, UpdatesInput, UpdatesVm, parse_connections, parse_max_jobs, parse_minutes,
    parse_ratio_percent, parse_speed_mb,
};
pub use strings::{Arg, Strings};
pub use update::{UpdateAction, UpdateHow, UpdateState, UpdateVm};
