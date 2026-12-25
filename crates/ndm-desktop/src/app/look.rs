//! Shared pieces of the look: file tiles, icons, panels, the speed graph, empty states.

use ndm_view::FileKind;

use super::*;
use crate::colors::with_opacity;

/// Seconds the speed graph covers.
pub(super) const SPEED_SECS: usize = 60;

/// Icon of a file kind.
fn kind_icon(k: FileKind) -> &'static str {
    match k {
        FileKind::Video => "icons/film.svg",
        FileKind::Audio => "icons/music.svg",
        FileKind::Image => "icons/image.svg",
        FileKind::Document => "icons/file-text.svg",
        FileKind::Archive => "icons/archive.svg",
        FileKind::Disc => "icons/disc-3.svg",
        FileKind::App => "icons/app-window.svg",
        FileKind::Model => "icons/box.svg",
        FileKind::Folder => "icons/folder.svg",
        FileKind::Other => "icons/file.svg",
    }
}

/// Icon of an action, where one helps to find it.
pub(super) fn action_icon(a: Action) -> Option<&'static str> {
    Some(match a {
        Action::Play => "icons/watch.svg",
        Action::Pause => "icons/pause.svg",
        Action::Resume | Action::StartNow => "icons/play.svg",
        Action::TryAgain => "icons/rotate-cw.svg",
        Action::ShowInFolder => "icons/folder-open.svg",
        Action::Cancel => "icons/x.svg",
        Action::Remove => "icons/list-x.svg",
        Action::MoveToTrash | Action::DeletePermanently => "icons/trash.svg",
        Action::UseAllDevices => "icons/monitor-smartphone.svg",
        Action::OnlyThisDevice => "icons/monitor.svg",
    })
}

/// Icon of a sidebar filter.
pub(super) fn filter_icon(f: Filter) -> &'static str {
    match f {
        Filter::All => "icons/layers.svg",
        Filter::Downloading => "icons/arrow-down-to-line.svg",
        Filter::Waiting => "icons/hourglass.svg",
        Filter::Paused => "icons/circle-pause.svg",
        Filter::Failed => "icons/circle-alert.svg",
        Filter::Done => "icons/circle-check.svg",
    }
}

pub(super) fn icon(path: &'static str, size: f32, color: Hsla) -> Svg {
    svg()
        .path(path)
        .size(px(size))
        .flex_none()
        .text_color(color)
}

impl NdmApp {
    /// The square that says what a file is.
    pub(super) fn tile(&self, kind: FileKind, size: f32) -> Div {
        let col = self.c.kind(kind);
        div()
            .size(px(size))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(size * 0.26))
            .bg(with_opacity(col, if self.dark { 0.18 } else { 0.13 }))
            .child(icon(kind_icon(kind), size * 0.5, col))
    }

    /// A panel on the window ground: everything right of the sidebar sits on one.
    pub(super) fn panel(&self) -> Div {
        div()
            .h_full()
            .flex()
            .flex_col()
            .bg(self.c.surface1)
            .border_1()
            .border_color(self.c.line)
            .rounded(px(theme::RADIUS_MD))
            .overflow_hidden()
    }

    /// A quiet box inside a panel that holds things that belong together.
    pub(super) fn card(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .p(px(theme::SPACE_4))
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(self.c.line)
    }

    /// One choice out of a few.
    pub(super) fn chip(
        &self,
        id: impl Into<ElementId>,
        role: Role,
        label: impl Into<SharedString>,
        on: bool,
    ) -> Stateful<Div> {
        let c = self.c;
        let label: SharedString = label.into();
        div()
            .id(id)
            .role(role)
            .aria_label(label.clone())
            .h(px(32.))
            .px(px(14.))
            .flex()
            .flex_none()
            .items_center()
            .cursor_pointer()
            .rounded_full()
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .border_1()
            .map(|d| {
                if on {
                    d.border_color(c.accent)
                        .bg(c.accent_soft)
                        .text_color(c.accent)
                } else {
                    d.border_color(c.line)
                        .text_color(c.ink_muted)
                        .hover(|d| d.bg(c.surface2).text_color(c.ink))
                }
            })
            .child(label)
    }

    /// Remember the speed once a second and redraw the graph while there is something on it.
    pub(super) fn watch_speed(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut ticks = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let ok = this.update(cx, |t, cx| {
                    let had = t.speeds.iter().any(|&v| v > 0);
                    if t.speeds.len() == SPEED_SECS {
                        t.speeds.pop_front();
                    }
                    let now = t.p.speed_total();
                    t.speeds.push_back(now);
                    if (had || now > 0) && t.window_visible && t.page == Page::List {
                        cx.notify();
                    }
                    ticks += 1;
                    if ticks.is_multiple_of(3) && t.window_visible {
                        t.refresh_devices();
                    }
                    if t.devices.is_pairing() {
                        // The time left.
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Speed now and over the last minute, one column per second. Gone when nothing has
    /// moved for a minute.
    pub(super) fn speed_card(&self) -> Option<AnyElement> {
        let peak = self.speeds.iter().copied().max().unwrap_or(0);
        let now = self.p.speed_total();
        if peak == 0 && now == 0 {
            return None;
        }
        let c = self.c;
        let s = self.p.strings();
        let top = peak.max(now).max(1) as f32;
        let pad = SPEED_SECS - self.speeds.len();
        // No room for every second: the latest half.
        let from = if self.narrow { SPEED_SECS / 2 } else { 0 };
        let bars = (from..SPEED_SECS).map(|i| {
            let v = i.checked_sub(pad).map_or(0, |i| self.speeds[i]);
            let last = i + 1 == SPEED_SECS;
            div()
                .flex_1()
                .rounded(px(1.5))
                .h(px(if v == 0 {
                    2.
                } else {
                    (44. * v as f32 / top).max(3.)
                }))
                .bg(if v == 0 {
                    c.line
                } else if last {
                    c.accent
                } else {
                    with_opacity(c.accent, 0.35 + 0.45 * i as f32 / SPEED_SECS as f32)
                })
        });
        let speed = format::speed(now);
        let peak = s.f("speed-peak", &[("speed", format::speed(peak).into())]);
        Some(
            div()
                .id("speed")
                .role(Role::Group)
                .aria_label(SharedString::from(format!("{speed}. {peak}")))
                .mx(px(theme::SPACE_6))
                .mb(px(12.))
                .px(px(theme::SPACE_4))
                .py(px(14.))
                .flex()
                .items_center()
                .gap(px(theme::SPACE_6))
                .rounded(px(theme::RADIUS_MD))
                .bg(c.surface0)
                .child(
                    div()
                        .w(px(120.))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(24.))
                                .line_height(px(30.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .whitespace_nowrap()
                                .child(speed),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(c.ink_muted)
                                .whitespace_nowrap()
                                .child(peak),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(44.))
                        .flex()
                        .items_end()
                        .gap(px(2.))
                        .children(bars),
                )
                .into_any_element(),
        )
    }

    /// The list has no rows: say why, and what to do when there is nothing at all yet.
    pub(super) fn empty_el(&self, text: String, cx: &mut Context<Self>) -> Div {
        let c = self.c;
        let s = self.p.strings();
        let start = self.p.count(Filter::All) == 0;
        div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .pb(px(48.))
            .when(start, |d| {
                d.child(icon("ndm-mark.svg", 104., c.accent))
                    .child(
                        div()
                            .mt(px(28.))
                            .text_size(px(20.))
                            .line_height(px(28.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(s.t("empty-title")),
                    )
                    .child(
                        div()
                            .mt(px(6.))
                            .mb(px(20.))
                            .max_w(px(380.))
                            .text_center()
                            .text_size(px(14.))
                            .line_height(px(21.))
                            .text_color(c.ink_muted)
                            .child(
                                s.f(
                                    "empty-help",
                                    &[(
                                        "key",
                                        if cfg!(target_os = "macos") {
                                            "\u{2318}N"
                                        } else {
                                            "Ctrl+N"
                                        }
                                        .into(),
                                    )],
                                ),
                            ),
                    )
                    .child(self.icon_text_button(
                        "add-empty",
                        Some("icons/plus.svg"),
                        s.t("action-add"),
                        Look::Primary,
                        cx,
                        |t, w, cx| t.open_add(None, w, cx),
                    ))
            })
            .when(!start, |d| {
                d.child(icon("icons/inbox.svg", 32., c.line_strong)).child(
                    div()
                        .mt(px(12.))
                        .text_size(px(14.))
                        .text_color(c.ink_muted)
                        .child(text),
                )
            })
    }
}
