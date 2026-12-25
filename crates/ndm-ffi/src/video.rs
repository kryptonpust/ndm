//! A video that a site sends in pieces, in the add sheet. The rules are those every app
//! follows (`ndm_view::video`).

pub(crate) use ndm_view::video::{Video, is_closed, is_playlist};

use crate::records::{PageState, VideoQuality};

/// The qualities to choose from, ready to draw.
pub(crate) fn state(video: &Video) -> PageState {
    let s = crate::shared_strings();
    PageState::Video {
        name: video
            .name()
            .map_or_else(|| s.t("video-name"), str::to_owned),
        length: ndm_view::video::length_text(video.seconds()),
        qualities: video
            .rows(s)
            .into_iter()
            .map(|r| VideoQuality {
                label: r.label,
                size: r.size,
                chosen: r.chosen,
            })
            .collect(),
    }
}
