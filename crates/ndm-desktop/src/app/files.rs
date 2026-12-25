//! Choosing the files of a torrent: in the add dialog, and in a dialog of its own for a
//! torrent that is in the list. What is ticked and shown is decided in `ndm_view::Picker`.

use ndm_view::{Check, PickRow, Picker, picker_of};

use super::*;

/// Height of one line of the list.
const LINE_H: f32 = 32.0;

/// The dialog for a torrent that is in the list.
pub(super) struct PickDialog {
    key: String,
    picker: Picker,
    /// The torrent has finished: the ticked files that are missing are downloaded.
    finished: bool,
}

/// Whose files are shown.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PickIn {
    Add,
    Job,
}

impl NdmApp {
    fn picker_mut(&mut self, which: PickIn) -> Option<&mut Picker> {
        match which {
            PickIn::Add => self.add.as_mut()?.form.picker_mut(),
            PickIn::Job => self.pick.as_mut().map(|p| &mut p.picker),
        }
    }

    fn picker(&self, which: PickIn) -> Option<&Picker> {
        match which {
            PickIn::Add => self.add.as_ref()?.form.picker(),
            PickIn::Job => self.pick.as_ref().map(|p| &p.picker),
        }
    }

    /// The search text changed: it belongs to the list that is showing.
    pub(super) fn search_files(&mut self, q: &str, cx: &mut Context<Self>) {
        let which = if self.pick.is_some() {
            PickIn::Job
        } else {
            PickIn::Add
        };
        if let Some(p) = self.picker_mut(which) {
            p.set_query(q);
        }
        cx.notify();
    }

    /// A new list is shown: the old search does not apply to it.
    pub(super) fn reset_file_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_search
            .update(cx, |s, cx| s.set_value(String::new(), window, cx));
    }

    /// "Choose files…" / "Get more files…".
    pub(super) fn open_pick(&mut self, id: RowId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(j) = self.p.job(id) else { return };
        let Some(picker) = picker_of(&j.input) else {
            return;
        };
        let dialog = PickDialog {
            key: j.input.key.clone(),
            finished: matches!(j.input.state, ndm_view::StateInput::Done),
            picker,
        };
        self.reset_file_search(window, cx);
        self.pick = Some(dialog);
        self.pick_search.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn can_save_pick(p: &PickDialog) -> bool {
        if p.finished {
            !p.picker.missing().is_empty()
        } else {
            !p.picker.selection().is_empty()
        }
    }

    fn save_pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.pick.take_if(|p| Self::can_save_pick(p)) else {
            return;
        };
        let _ = self.cmd_tx.send(Cmd::SelectFiles {
            key: p.key,
            files: p.picker.selection(),
            first: p.picker.first(),
        });
        self.close_dialogs(window, cx);
    }

    pub(super) fn pick_dialog(&self, p: &PickDialog, cx: &mut Context<Self>) -> AnyElement {
        let s = self.p.strings();
        let can = Self::can_save_pick(p);
        let save = self.button(
            "pick-save",
            s.t(if p.finished {
                "pick-download"
            } else {
                "pick-save"
            }),
            true,
            cx,
            |t, w, cx| t.save_pick(w, cx),
        );
        let body = div()
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(self.file_picker(PickIn::Job, (self.window_h - 330.).clamp(130., 640.), cx))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(self.text_button(
                        "pick-cancel",
                        s.t("add-cancel"),
                        false,
                        cx,
                        |t, w, cx| t.close_dialogs(w, cx),
                    ))
                    .child(if can { save } else { save.opacity(0.45) }),
            );
        self.dialog_shell(s.t("pick-title"), body.into_any_element(), 680.)
            .into_any_element()
    }

    /// Search, "select all" and the list. `height` is that of a long list.
    pub(super) fn file_picker(&self, which: PickIn, height: f32, cx: &mut Context<Self>) -> Div {
        let c = self.c;
        let s = self.p.strings();
        let Some(p) = self.picker(which) else {
            return div();
        };
        let rows = Rc::new(p.rows(s));
        let (all, none) = if p.is_searching() {
            ("pick-all-shown", "pick-none-shown")
        } else {
            ("pick-all", "pick-none")
        };
        let many = p.files().len() > 6;
        let list_h = (rows.len().max(1) as f32 * LINE_H + 2.).min(height);
        let sizes = Rc::new(vec![size(px(0.), px(LINE_H)); rows.len()]);
        let list = v_virtual_list(cx.entity(), "pick-rows", sizes, {
            let rows = rows.clone();
            move |this, range, _w, cx| {
                range
                    .filter_map(|i| rows.get(i))
                    .map(|r| this.pick_row(which, r, cx).into_any_element())
                    .collect()
            }
        })
        .track_scroll(&self.pick_scroll);
        let set = |id: &'static str, label: &str, on: bool, cx: &mut Context<Self>| {
            self.text_button(id, s.t(label), false, cx, move |t, _, cx| {
                if let Some(p) = t.picker_mut(which) {
                    p.set_shown(on);
                }
                cx.notify();
            })
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(many, |d| {
                d.child(Input::new(&self.pick_search).aria_label(s.t("pick-search")))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(c.ink_muted)
                            .child(p.summary(s)),
                    )
                    .child(
                        div()
                            .flex()
                            .child(set("pick-all", all, true, cx))
                            .child(set("pick-none", none, false, cx)),
                    ),
            )
            .child(
                div()
                    .h(px(list_h))
                    .relative()
                    .border_1()
                    .border_color(c.line)
                    .rounded(px(theme::RADIUS_SM))
                    .overflow_hidden()
                    .map(|d| {
                        if rows.is_empty() {
                            d.flex()
                                .items_center()
                                .px(px(10.))
                                .text_size(px(13.))
                                .text_color(c.ink_muted)
                                .child(s.t("pick-nothing"))
                        } else {
                            d.child(list).child(Scrollbar::vertical(&self.pick_scroll))
                        }
                    }),
            )
            .when(many, |d| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .text_color(c.ink_muted)
                        .child(s.t("pick-hint")),
                )
            })
    }

    fn pick_row(&self, which: PickIn, r: &PickRow, cx: &mut Context<Self>) -> Stateful<Div> {
        let c = self.c;
        let s = self.p.strings();
        let line = |id: ElementId| {
            div()
                .id(id)
                .h(px(LINE_H))
                .w_full()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(10.))
                .text_size(px(13.))
                .cursor_pointer()
                .hover(|d| d.bg(c.surface2))
        };
        let note = |text: String| {
            figure(div())
                .flex_none()
                .text_size(px(12.))
                .text_color(c.ink_muted)
                .child(text)
        };
        match r {
            PickRow::Folder {
                path,
                check,
                first,
                summary,
            } => {
                let (a, b) = (path.clone(), path.clone());
                line(ElementId::Name(format!("pick-dir-{path}").into()))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        if let Some(p) = t.picker_mut(which) {
                            p.click_folder(&a);
                        }
                        cx.notify();
                    }))
                    .child(match check {
                        Check::Some => self
                            .checkbox("dir-check", false, path.clone())
                            .text_color(c.ink)
                            .child("\u{2013}"),
                        o => self.checkbox("dir-check", *o == Check::All, path.clone()),
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(path.clone()),
                    )
                    .child(note(summary.clone()))
                    .child(self.first_mark("dir-first", *first, cx, move |t, cx| {
                        if let Some(p) = t.picker_mut(which) {
                            p.click_folder_first(&b);
                        }
                        cx.notify();
                    }))
            }
            PickRow::File {
                index,
                name,
                size,
                selected,
                first,
                there,
                indent,
            } => {
                let index = *index;
                line(ElementId::from(("pick-file", index as usize)))
                    .when(*indent, |d| d.pl(px(30.)))
                    .on_click(cx.listener(move |t, ev: &ClickEvent, _, cx| {
                        if let Some(p) = t.picker_mut(which) {
                            p.click(index, ev.modifiers().shift);
                        }
                        cx.notify();
                    }))
                    .child(
                        self.checkbox("file-check", *selected, name.clone())
                            .when(*there, |d| d.opacity(0.45)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(!selected, |d| d.text_color(c.ink_muted))
                            .child(name.clone()),
                    )
                    .child(note(size.clone()))
                    .child(if *there {
                        div()
                            .id("there")
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(c.ink_muted)
                            .child(s.t("pick-there"))
                    } else {
                        self.first_mark("file-first", *first, cx, move |t, cx| {
                            if let Some(p) = t.picker_mut(which) {
                                p.click_first(index);
                            }
                            cx.notify();
                        })
                    })
            }
        }
    }

    /// The arrow that puts a file before the others.
    fn first_mark(
        &self,
        id: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let c = self.c;
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(SharedString::from(self.p.strings().t("pick-first")))
            .flex_none()
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_size(px(14.))
            .map(|d| {
                if on {
                    d.bg(c.accent).text_color(c.on_accent)
                } else {
                    d.text_color(c.ink_muted).hover(|d| d.bg(c.line))
                }
            })
            .on_click(cx.listener(move |t, _, _, cx| {
                // Not a click on the line below it.
                cx.stop_propagation();
                act(t, cx);
            }))
            .child("\u{2191}")
    }

    /// The files of a torrent in the details pane, with "Play" for videos.
    pub(super) fn files_list(&self, d: &DetailsVm, cx: &mut Context<Self>) -> Div {
        let c = self.c;
        let s = self.p.strings();
        let id = d.id;
        let muted = |text: String| div().text_size(px(13.)).text_color(c.ink_muted).child(text);
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(muted(s.t("details-files-heading")))
                    .child(muted(d.files_summary.clone())),
            )
            .when_some(d.files_button.clone(), |x, label| {
                x.child(div().flex().child(self.button(
                    "files-choose",
                    label,
                    false,
                    cx,
                    move |t, w, cx| t.open_pick(id, w, cx),
                )))
            })
            .children(d.files.iter().map(|f| {
                let index = f.index;
                div()
                    .id(("file", index as usize))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .when(f.first, |x| x.font_weight(FontWeight::MEDIUM))
                                    .child(if f.first {
                                        format!("\u{2191} {}", f.name)
                                    } else {
                                        f.name.clone()
                                    }),
                            )
                            .when(f.playable, |x| {
                                x.child(
                                    self.play_icon(
                                        ("file-play", index as usize),
                                        id,
                                        Some(index),
                                        cx,
                                    )
                                    .size(px(22.)),
                                )
                            })
                            .child(
                                figure(div())
                                    .flex_none()
                                    .text_size(px(12.))
                                    .text_color(c.ink_muted)
                                    .child(f.percent.clone()),
                            ),
                    )
                    .child(self.bar(
                        &[Segment {
                            share: 1.0,
                            fill: f.fill,
                            who: ndm_view::Who::This,
                        }],
                        3.,
                        0.,
                        false,
                    ))
            }))
            .when(!d.files_more.is_empty(), |x| {
                x.child(muted(d.files_more.clone()))
            })
    }

    /// Open a video or audio file (for a torrent `file`, or its largest) in a player.
    pub(super) fn play(&mut self, id: RowId, file: Option<u32>, cx: &mut Context<Self>) {
        if let Some(key) = self.p.key_of(id).cloned() {
            self.toast = None;
            let _ = self.cmd_tx.send(Cmd::Play { key, file });
            cx.notify();
        }
    }
}
