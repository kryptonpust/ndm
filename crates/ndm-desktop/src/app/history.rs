//! The History page: finished, failed and cancelled downloads by day. Words and
//! grouping come from `ndm_view::history`; this file draws and forwards.

use ndm_view::{HistoryAction, HistoryFilter, HistoryRow, Outcome};

use super::*;

/// How many entries are drawn before "Show more" (the list is not virtualised).
const PAGE: usize = 150;

/// State of the History page.
pub(super) struct HistoryUi {
    search: Entity<InputState>,
    filter: HistoryFilter,
    query: String,
    shown: usize,
    _sub: Subscription,
}

fn history_icon(a: HistoryAction) -> &'static str {
    match a {
        HistoryAction::Open => "icons/file.svg",
        HistoryAction::ShowInFolder => "icons/folder-open.svg",
        HistoryAction::CopyLink => "icons/link.svg",
        HistoryAction::DownloadAgain => "icons/download.svg",
        HistoryAction::CheckAgain => "icons/badge-check.svg",
        HistoryAction::Remove => "icons/list-x.svg",
    }
}

impl NdmApp {
    pub(super) fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::History;
        if self.history_ui.is_none() {
            let ph = self.p.strings().t("history-search");
            let search = cx.new(|cx| InputState::new(window, cx).placeholder(ph));
            let sub = cx.subscribe(&search, |this, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    if let Some(h) = &mut this.history_ui {
                        h.query = q;
                        h.shown = PAGE;
                    }
                    cx.notify();
                }
            });
            self.history_ui = Some(HistoryUi {
                search,
                filter: HistoryFilter::All,
                query: String::new(),
                shown: PAGE,
                _sub: sub,
            });
        }
        cx.notify();
    }

    fn history_action(&mut self, row: &HistoryRow, a: HistoryAction, cx: &mut Context<Self>) {
        match a {
            HistoryAction::Open => {
                let path = row.path.clone();
                std::thread::spawn(move || {
                    let _ = opener::open(&path);
                });
            }
            HistoryAction::ShowInFolder => self.do_action(row.id, Action::ShowInFolder, cx),
            HistoryAction::CopyLink => {
                cx.write_to_clipboard(ClipboardItem::new_string(row.link.clone()));
                self.snack = None;
                self.toast = None;
            }
            HistoryAction::DownloadAgain => {
                let _ = self.cmd_tx.send(Cmd::Redownload {
                    url: row.link.clone(),
                    folder: row.folder.clone(),
                });
            }
            HistoryAction::CheckAgain => {
                let _ = self.cmd_tx.send(Cmd::Verify(row.key.clone()));
            }
            HistoryAction::Remove => {
                // Finished entries just leave the list; an unfinished one asks first (its part is deleted).
                self.do_action(row.id, Action::Remove, cx);
            }
        }
        cx.notify();
    }

    /// The "Clear history" confirmation: says what goes and what stays.
    pub(super) fn clear_history_dialog(
        &self,
        keys: Vec<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = self.c;
        let s = self.p.strings();
        let body = div()
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(
                div()
                    .text_size(px(15.))
                    .text_color(c.ink_muted)
                    .child(s.f("history-clear-body", &[("count", keys.len().into())])),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(self.text_button(
                        "confirm-no",
                        s.t("history-clear-cancel"),
                        false,
                        cx,
                        |t, w, cx| t.close_dialogs(w, cx),
                    ))
                    .child(self.button(
                        "confirm-yes",
                        s.t("history-clear-confirm"),
                        true,
                        cx,
                        move |t, w, cx| {
                            let _ = t.cmd_tx.send(Cmd::ClearHistory(keys.clone()));
                            t.close_dialogs(w, cx);
                        },
                    )),
            );
        self.dialog_shell(s.t("history-clear-title"), body.into_any_element(), 440.)
            .into_any_element()
    }

    fn history_row_el(&self, r: &HistoryRow, n: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let c = self.c;
        let s = self.p.strings();
        let actions = r.actions.iter().enumerate().map(|(i, &a)| {
            let row = r.clone();
            let key = ("history-action", n * 8 + i);
            let label = s.t(a.label_id());
            // The likely one in words, the others as icons that say what they do.
            if i == 0 {
                self.button(key, label, false, cx, move |t, _, cx| {
                    t.history_action(&row, a, cx)
                })
                .h(px(30.))
                .text_size(px(13.))
                .mr(px(4.))
            } else {
                self.icon_button(key, history_icon(a), label, cx, move |t, _, cx| {
                    t.history_action(&row, a, cx)
                })
            }
        });
        div()
            .id(("history-row", n))
            .role(Role::ListItem)
            .aria_label(SharedString::from(format!(
                "{}, {}, {}",
                r.name, r.detail, r.outcome_text
            )))
            .px(px(12.))
            .py(px(10.))
            .flex()
            .items_center()
            .gap(px(14.))
            .rounded(px(theme::RADIUS_MD))
            .hover(|d| d.bg(c.surface0))
            .child(self.tile(r.kind, 40.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .line_height(px(21.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(r.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(c.ink_muted)
                            .child(r.detail.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(match r.outcome {
                                Outcome::Failed => c.danger,
                                Outcome::Done => c.ok,
                                Outcome::Cancelled => c.ink_muted,
                            })
                            .child(r.outcome_text.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .children(actions),
            )
    }

    /// The History page, in place of the list and the details pane.
    pub(super) fn history_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.c;
        let s = self.p.strings();
        let Some(ui) = self.history_ui.as_ref() else {
            return self.page_shell("history-title", s.t("history-title"), None, div());
        };
        let vm = self.p.history(ui.filter, &ui.query, &self.view_ctx());
        let clear = (vm.total > 0).then(|| {
            let keys = vm.all_keys.clone();
            self.button(
                "history-clear",
                vm.clear_label.clone(),
                false,
                cx,
                move |t, _, cx| {
                    t.confirm = Some(Confirm::ClearHistory(keys.clone()));
                    cx.notify();
                },
            )
            .into_any_element()
        });
        let chips: Vec<_> = vm
            .chips
            .iter()
            .enumerate()
            .map(|(i, (f, label, sel))| {
                let f = *f;
                let sel = *sel;
                self.chip(("history-chip", i), Role::Button, label.clone(), sel)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(h) = &mut this.history_ui {
                            h.filter = f;
                            h.shown = PAGE;
                        }
                        cx.notify();
                    }))
            })
            .collect();

        let mut n = 0usize;
        let mut remaining = ui.shown;
        let mut groups = Vec::new();
        for g in &vm.groups {
            if remaining == 0 {
                break;
            }
            let take = g.rows.len().min(remaining);
            remaining -= take;
            let rows: Vec<_> = g.rows[..take]
                .iter()
                .map(|r| {
                    n += 1;
                    self.history_row_el(r, n, cx)
                })
                .collect();
            groups.push(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id(("history-day", groups.len()))
                            .role(Role::Heading)
                            .aria_label(g.title.clone())
                            .px(px(12.))
                            .pt(px(16.))
                            .pb(px(6.))
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(c.ink_muted)
                            .child(g.title.clone()),
                    )
                    .children(rows),
            );
        }
        let more = (vm.shown > ui.shown).then(|| {
            div().flex().pt(px(12.)).child(self.button(
                "history-more",
                s.t("history-more"),
                false,
                cx,
                |t, _, cx| {
                    if let Some(h) = &mut t.history_ui {
                        h.shown += PAGE;
                    }
                    cx.notify();
                },
            ))
        });

        let body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(theme::SPACE_6))
                    .pb(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div().max_w(px(420.)).child(
                            Input::new(&ui.search)
                                .prefix(icon("icons/search.svg", 15., c.ink_muted))
                                .aria_label(s.t("history-search")),
                        ),
                    )
                    .child(div().flex().gap(px(8.)).children(chips)),
            )
            .child(
                div()
                    .id("history-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .px(px(theme::SPACE_6))
                    .pb(px(32.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .children(groups)
                            .children(vm.empty.clone().map(|e| {
                                div()
                                    .pt(px(24.))
                                    .text_size(px(14.))
                                    .text_color(c.ink_muted)
                                    .child(e)
                            }))
                            .children(more),
                    ),
            );
        self.page_shell("history-title", vm.title.clone(), clear, body)
    }
}
