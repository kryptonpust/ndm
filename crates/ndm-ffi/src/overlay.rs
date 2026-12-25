//! The tab at the edge of the screen over other apps (`work/ProgressOverlay.kt` draws it):
//! when it is shown, what the switch for it says, and what is in it.

use ndm_view::format;
use ndm_view::row::row_vm;

use crate::app::{Core, ctx, is_active, lock};

/// Everything that decides whether the bar is on the screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, uniffi::Record)]
pub struct OverlaySight {
    /// The person turned it on.
    pub wanted: bool,
    /// Android lets NDM draw over other apps.
    pub allowed: bool,
    /// NDM is on the screen.
    pub visible: bool,
    /// Something NDM opened lies on top of it: a picker, a settings page.
    pub other_screen: bool,
    /// Downloads that run, wait in line or are being saved.
    pub active: u32,
    pub screen_on: bool,
    /// The lock screen is up.
    pub locked: bool,
    /// The person closed the bar for the current downloads.
    pub closed: bool,
}

#[uniffi::export]
pub fn overlay_shows(s: OverlaySight) -> bool {
    s.wanted
        && s.allowed
        && !s.visible
        && !s.other_screen
        && s.active > 0
        && s.screen_on
        && !s.locked
        && !s.closed
}

/// Whether the current downloads are over, so that closing the bar no longer counts.
/// Downloads that only stopped (no network) are not over.
#[uniffi::export]
pub fn overlay_run_over(active: u32, stopped_with_work: bool) -> bool {
    active == 0 && !stopped_with_work
}

/// The switch in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum OverlaySetting {
    Off,
    On,
    /// It was on, and Android no longer allows it.
    Lost,
}

/// `granted`: it has been allowed since the person last turned it on. Without that, a
/// person who came back from Android's page without allowing it is told nothing.
#[uniffi::export]
pub fn overlay_setting(wanted: bool, granted: bool, allowed: bool) -> OverlaySetting {
    match (wanted, allowed, granted) {
        (true, true, _) => OverlaySetting::On,
        (true, false, true) => OverlaySetting::Lost,
        _ => OverlaySetting::Off,
    }
}

/// How many downloads the tab and the card show by themselves; the rest are counted.
const SHOWN: usize = 4;

/// One download in the tab and in the card.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OverlayItem {
    pub name: String,
    /// 0..=1000; `None` while the size is unknown.
    pub permille: Option<u32>,
    /// "43% · 4.2 MB/s", or "43% · Queued" while nothing moves. No percent while the size is
    /// unknown.
    pub line: String,
}

/// What the tab and the card show.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OverlayBar {
    /// The oldest first, so that no line changes its place as they go on.
    pub items: Vec<OverlayItem>,
    /// Active downloads that are not among `items`.
    pub more: u32,
    /// "and 3 more"; empty when there are none.
    pub more_line: String,
    /// "NDM, 3 downloads, 43%": what a screen reader says for the tab.
    pub summary: String,
}

/// An active download, as far as the overlay needs it.
struct Download {
    id: u64,
    created_at_ms: i64,
    name: String,
    done: u64,
    size: Option<u64>,
    /// Formatted; empty while nothing moves.
    speed: String,
    /// "Queued", "Checking…": for when there is no speed.
    state: String,
}

/// 0..=1000 of `done` in `total`; `None` while the total is unknown.
fn permille(done: u128, total: u128) -> Option<u32> {
    (total > 0)
        .then(|| u32::try_from(done.min(total) * 1000 / total).ok())
        .flatten()
}

fn percent(permille: u32) -> String {
    format::percent(u64::from(permille), 1000)
}

fn bar(mut active: Vec<Download>, strings: &ndm_view::Strings) -> Option<OverlayBar> {
    if active.is_empty() {
        return None;
    }
    active.sort_by_key(|d| (d.created_at_ms, d.id));

    let known = active.iter().all(|d| d.size.is_some_and(|s| s > 0));
    let (done, total) = active.iter().fold((0u128, 0u128), |(done, total), d| {
        let size = d.size.unwrap_or(0);
        (
            done + u128::from(d.done.min(size)),
            total + u128::from(size),
        )
    });
    let mut summary = strings.f("overlay-summary", &[("count", active.len().into())]);
    if let Some(p) = permille(done, total).filter(|_| known) {
        summary = format!("{summary}, {}", percent(p));
    }

    let more = active.len().saturating_sub(SHOWN);
    let more_line = if more > 0 {
        strings.f("overlay-more", &[("count", more.into())])
    } else {
        String::new()
    };
    let items = active
        .into_iter()
        .take(SHOWN)
        .map(|d| {
            let permille = d.size.and_then(|s| permille(d.done.into(), s.into()));
            let doing = if d.speed.is_empty() { d.state } else { d.speed };
            let line = [permille.map(percent), Some(doing)]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" \u{b7} ");
            OverlayItem {
                name: d.name,
                permille,
                line,
            }
        })
        .collect();
    Some(OverlayBar {
        items,
        more: u32::try_from(more).unwrap_or(u32::MAX),
        more_line,
        summary,
    })
}

#[uniffi::export]
impl Core {
    /// What the tab over other apps shows now; `None` when nothing is active. Asked about
    /// once a second, only while the tab is on the screen.
    pub fn overlay_bar(&self) -> Option<OverlayBar> {
        let ctx = ctx();
        let ui = lock(&self.ui);
        let strings = ui.p.strings();
        let active =
            ui.p.model()
                .iter()
                .filter(|j| is_active(&j.input.state))
                .map(|j| {
                    let row = row_vm(j, strings, &ctx);
                    Download {
                        id: j.id.0,
                        created_at_ms: j.input.created_at_ms,
                        name: row.name,
                        done: j.input.bytes_done,
                        size: j.input.size,
                        speed: row.speed,
                        // The state is the last run of the row's second line.
                        state: row
                            .secondary
                            .last()
                            .map_or(String::new(), |r| r.text.clone()),
                    }
                })
                .collect();
        bar(active, strings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> OverlaySight {
        OverlaySight {
            wanted: true,
            allowed: true,
            active: 1,
            screen_on: true,
            ..OverlaySight::default()
        }
    }

    fn with(change: impl FnOnce(&mut OverlaySight)) -> bool {
        let mut s = ready();
        change(&mut s);
        overlay_shows(s)
    }

    #[test]
    fn shown_only_when_nothing_speaks_against_it() {
        assert!(overlay_shows(ready()));
        assert!(!with(|s| s.wanted = false));
        assert!(!with(|s| s.allowed = false));
        assert!(!with(|s| s.visible = true));
        assert!(!with(|s| s.other_screen = true));
        assert!(!with(|s| s.active = 0));
        assert!(!with(|s| s.screen_on = false));
        assert!(!with(|s| s.locked = true));
        assert!(!with(|s| s.closed = true));
    }

    #[test]
    fn a_run_is_over_when_nothing_is_left_to_go_on_with() {
        assert!(overlay_run_over(0, false));
        assert!(!overlay_run_over(0, true));
        assert!(!overlay_run_over(2, false));
    }

    #[test]
    fn the_switch_says_it_was_lost_only_after_it_was_allowed() {
        use OverlaySetting::{Lost, Off, On};
        assert_eq!(overlay_setting(false, false, true), Off);
        assert_eq!(overlay_setting(false, true, false), Off);
        assert_eq!(overlay_setting(true, false, false), Off);
        assert_eq!(overlay_setting(true, false, true), On);
        assert_eq!(overlay_setting(true, true, true), On);
        assert_eq!(overlay_setting(true, true, false), Lost);
    }

    fn download(id: u64, created_at_ms: i64, done: u64, size: Option<u64>) -> Download {
        Download {
            id,
            created_at_ms,
            name: format!("{id}.iso"),
            done,
            size,
            speed: String::new(),
            state: "Queued".to_owned(),
        }
    }

    fn names(bar: &OverlayBar) -> Vec<&str> {
        bar.items.iter().map(|i| i.name.as_str()).collect()
    }

    #[test]
    fn a_single_download_has_its_percent_and_speed() {
        let s = crate::strings();
        let mut one = download(1, 0, 430, Some(1000));
        one.speed = format::speed(4_200_000);
        let bar = bar(vec![one], &s).unwrap();
        assert_eq!(names(&bar), ["1.iso"]);
        assert_eq!(bar.items[0].permille, Some(430));
        assert_eq!(
            bar.items[0].line,
            format!("43% \u{b7} {}", format::speed(4_200_000))
        );
        assert_eq!((bar.more, bar.more_line.as_str()), (0, ""));
        assert_eq!(bar.summary, "NDM, 1 download, 43%");
    }

    #[test]
    fn the_oldest_come_first_however_far_they_are() {
        let s = crate::strings();
        let list = vec![
            download(3, 20, 9, Some(10)),
            download(2, 10, 1, Some(10)),
            download(1, 20, 5, Some(10)),
        ];
        let bar = bar(list, &s).unwrap();
        assert_eq!(names(&bar), ["2.iso", "1.iso", "3.iso"]);
        assert_eq!(bar.summary, "NDM, 3 downloads, 50%");
    }

    #[test]
    fn one_that_waits_says_so() {
        let bar = bar(vec![download(1, 0, 0, Some(10))], &crate::strings()).unwrap();
        assert_eq!(bar.items[0].line, "0% \u{b7} Queued");
    }

    #[test]
    fn past_four_the_rest_are_counted() {
        let s = crate::strings();
        let list = (1..=7)
            .rev()
            .map(|n| download(n, i64::try_from(n).unwrap(), 1, Some(4)))
            .collect();
        let bar = bar(list, &s).unwrap();
        assert_eq!(names(&bar), ["1.iso", "2.iso", "3.iso", "4.iso"]);
        assert_eq!((bar.more, bar.more_line.as_str()), (3, "and 3 more"));
        assert_eq!(bar.summary, "NDM, 7 downloads, 25%");
    }

    #[test]
    fn an_unknown_size_leaves_the_percent_out() {
        let s = crate::strings();
        let mut moving = download(1, 0, 5, None);
        moving.speed = format::speed(1000);
        let waiting = download(2, 1, 0, Some(0));
        let bar = bar(vec![moving, waiting], &s).unwrap();
        assert_eq!(bar.items[0].permille, None);
        assert_eq!(bar.items[0].line, format::speed(1000));
        assert_eq!(bar.items[1].permille, None);
        assert_eq!(bar.items[1].line, "Queued");
        assert_eq!(bar.summary, "NDM, 2 downloads");
    }

    #[test]
    fn nothing_active_shows_nothing() {
        assert_eq!(bar(Vec::new(), &crate::strings()), None);
    }
}
