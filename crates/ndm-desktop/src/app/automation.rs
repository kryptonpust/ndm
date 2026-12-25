//! The Automation page (download window, speed limit, conditions for new
//! downloads, watched folders) and the "When" part of the add dialog. All
//! words and checks come from `ndm-view`; this file draws and forwards.

use ndm_types::automation::{JobAutomation, NewWatchFolder};
use ndm_view::{AutomationInput, DaysPreset, Schedule, When, WindowForm};

use super::*;

/// State of the Automation page's "add a window" form.
pub(super) struct AutoUi {
    form: WindowForm,
    from: Entity<InputState>,
    to: Entity<InputState>,
    cap: Entity<InputState>,
    /// Watched folders: where downloads go, and where processed files move to.
    dest: Entity<InputState>,
    done: Entity<InputState>,
    /// The watched folder being changed (its id).
    watch_edit: Option<i64>,
    error: Option<String>,
    _subs: Vec<Subscription>,
}

impl NdmApp {
    /// Show the page (and ask the daemon for its current state).
    pub(super) fn open_automation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Automation;
        if self.auto_ui.is_none() {
            let s = self.p.strings();
            let (ph_from, ph_to, ph_cap) =
                ("01:00", "07:00", s.t("automation-window-cap-placeholder"));
            let from = cx.new(|cx| InputState::new(window, cx).placeholder(ph_from));
            let to = cx.new(|cx| InputState::new(window, cx).placeholder(ph_to));
            let cap = cx.new(|cx| InputState::new(window, cx).placeholder(ph_cap));
            let dest = cx.new(|cx| {
                InputState::new(window, cx).placeholder(s.t("automation-watch-dest-placeholder"))
            });
            let done = cx.new(|cx| {
                InputState::new(window, cx).placeholder(s.t("automation-watch-done-placeholder"))
            });
            let mut subs = Vec::new();
            for (which, input) in [(0, &from), (1, &to), (2, &cap)] {
                subs.push(cx.subscribe_in(
                    input,
                    window,
                    move |this, input, ev: &InputEvent, _window, cx| match ev {
                        InputEvent::Change => {
                            let v = input.read(cx).value().to_string();
                            if let Some(u) = &mut this.auto_ui {
                                match which {
                                    0 => u.form.from = v,
                                    1 => u.form.to = v,
                                    _ => u.form.cap = v,
                                }
                            }
                        }
                        InputEvent::PressEnter { .. } => this.submit_window(cx),
                        _ => {}
                    },
                ));
            }
            self.auto_ui = Some(AutoUi {
                form: WindowForm::default(),
                from,
                to,
                cap,
                dest,
                done,
                watch_edit: None,
                error: None,
                _subs: subs,
            });
        }
        let _ = self.cmd_tx.send(Cmd::AutomationLoad);
        cx.notify();
    }

    fn submit_window(&mut self, cx: &mut Context<Self>) {
        let strings = self.p.strings();
        let Some(u) = &mut self.auto_ui else { return };
        match u.form.request(strings) {
            Ok(req) => {
                u.error = None;
                let _ = self.cmd_tx.send(Cmd::AddWindow(req));
            }
            Err(e) => u.error = Some(e),
        }
        cx.notify();
    }

    fn set_defaults(&mut self, unmetered: bool, on_power: bool, cx: &mut Context<Self>) {
        let _ = self.cmd_tx.send(Cmd::SetDefaults {
            unmetered,
            on_power,
        });
        cx.notify();
    }

    /// The two optional fields of the watched-folder form, empty ones as `None`.
    fn watch_fields(&self, cx: &App) -> (Option<String>, Option<String>) {
        let Some(u) = &self.auto_ui else {
            return (None, None);
        };
        let text = |e: &Entity<InputState>| {
            let v = e.read(cx).value().trim().to_owned();
            (!v.is_empty()).then_some(v)
        };
        (text(&u.dest), text(&u.done))
    }

    /// Put a watched folder's settings into the form and switch it to "Save changes".
    fn edit_watch(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(w) = self
            .automation
            .as_ref()
            .and_then(|a| a.watch.iter().find(|w| w.id == id).cloned())
        else {
            return;
        };
        if let Some(u) = &mut self.auto_ui {
            u.watch_edit = Some(id);
            let (d, n) = (u.dest.clone(), u.done.clone());
            d.update(cx, |s, cx| {
                s.set_value(w.dest.clone().unwrap_or_default(), window, cx)
            });
            n.update(cx, |s, cx| {
                s.set_value(w.done_dir.clone().unwrap_or_default(), window, cx)
            });
        }
        cx.notify();
    }

    fn save_watch_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (dest, done_dir) = self.watch_fields(cx);
        let Some(id) = self.auto_ui.as_ref().and_then(|u| u.watch_edit) else {
            return;
        };
        let Some(path) = self
            .automation
            .as_ref()
            .and_then(|a| a.watch.iter().find(|w| w.id == id).map(|w| w.path.clone()))
        else {
            return;
        };
        let _ = self.cmd_tx.send(Cmd::EditWatch {
            id,
            new: NewWatchFolder {
                path,
                dest,
                done_dir,
            },
        });
        self.finish_watch_form(window, cx);
    }

    fn finish_watch_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(u) = &mut self.auto_ui {
            u.watch_edit = None;
            let (d, n) = (u.dest.clone(), u.done.clone());
            d.update(cx, |s, cx| s.set_value("", window, cx));
            n.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    fn choose_watch_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (dest, done_dir) = self.watch_fields(cx);
        let start = self.default_folder();
        let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
        std::thread::spawn(move || {
            let mut d = rfd::FileDialog::new().set_title("Choose folder to watch");
            if !start.is_empty() {
                d = d.set_directory(&start);
            }
            let _ = tx.send(d.pick_folder().map(|p| p.display().to_string()));
        });
        cx.spawn_in(window, async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(Some(path)) => {
                        this.update(cx, |t, _| {
                            let _ = t.cmd_tx.send(Cmd::AddWatch(NewWatchFolder {
                                path,
                                dest: dest.clone(),
                                done_dir: done_dir.clone(),
                            }));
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

    pub(super) fn section_title(&self, text: String) -> Div {
        div()
            .text_size(px(16.))
            .line_height(px(24.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(text)
    }

    pub(super) fn help_text(&self, text: String) -> Div {
        div()
            .text_size(px(13.))
            .line_height(px(18.))
            .text_color(self.c.ink_muted)
            .child(text)
    }

    pub(super) fn field_label(&self, text: String) -> Div {
        div()
            .text_size(px(13.))
            .text_color(self.c.ink_muted)
            .child(text)
    }

    /// One line of a list (a window or a folder) with its remove button.
    #[allow(clippy::too_many_arguments)]
    fn auto_line(
        &self,
        id: (&'static str, usize),
        text: String,
        detail: String,
        remove: String,
        extra: Option<Stateful<Div>>,
        cx: &mut Context<Self>,
        on_remove: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Div {
        let c = self.c;
        div()
            .flex()
            .items_center()
            .gap(px(12.))
            .min_h(px(44.))
            .px(px(12.))
            .py(px(6.))
            .border_1()
            .border_color(c.line)
            .rounded(px(theme::RADIUS_SM))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().truncate().text_size(px(14.)).child(text))
                    .when(!detail.is_empty(), |d| {
                        d.child(
                            div()
                                .truncate()
                                .text_size(px(13.))
                                .text_color(c.ink_muted)
                                .child(detail),
                        )
                    }),
            )
            .children(extra)
            .child(self.text_button(id, remove, false, cx, on_remove))
    }

    /// The Automation page, in place of the list and the details pane.
    pub(super) fn automation_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.c;
        let s = self.p.strings();
        let input = self
            .automation
            .as_ref()
            .map(AutomationInput::from)
            .unwrap_or_default();
        let vm = input.view(s, &self.view_ctx());
        let (u_form, error) = self
            .auto_ui
            .as_ref()
            .map_or((WindowForm::default(), None), |u| {
                (u.form.clone(), u.error.clone())
            });

        let windows = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(vm.windows.iter().map(|w| {
                let id = w.id;
                self.auto_line(
                    ("window", id as usize),
                    w.text.clone(),
                    w.detail.clone(),
                    s.t("automation-window-remove"),
                    None,
                    cx,
                    move |t, _, _| {
                        let _ = t.cmd_tx.send(Cmd::RemoveWindow(id));
                    },
                )
            }))
            .when(vm.windows.is_empty(), |d| {
                d.child(self.help_text(s.t("automation-window-none")))
            });

        let watch = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(vm.watch.iter().map(|w| {
                let id = w.id;
                self.auto_line(
                    ("watch", id as usize),
                    w.text.clone(),
                    w.detail.clone(),
                    s.t("automation-watch-remove"),
                    Some(self.text_button(
                        ("watch-edit", id as usize),
                        s.t("automation-watch-edit"),
                        false,
                        cx,
                        move |t, w, cx| t.edit_watch(id, w, cx),
                    )),
                    cx,
                    move |t, _, _| {
                        let _ = t.cmd_tx.send(Cmd::RemoveWatch(id));
                    },
                )
            }))
            .when(vm.watch.is_empty(), |d| {
                d.child(self.help_text(s.t("automation-watch-none")))
            })
            .children(self.auto_ui.as_ref().map(|u| {
                let editing = u.watch_edit.is_some();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .gap(px(12.))
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .child(self.field_label(s.t("automation-watch-dest-label")))
                                    .child(
                                        Input::new(&u.dest)
                                            .aria_label(s.t("automation-watch-dest-label")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .child(self.field_label(s.t("automation-watch-done-label")))
                                    .child(
                                        Input::new(&u.done)
                                            .aria_label(s.t("automation-watch-done-label")),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .when(!editing, |d| {
                                d.child(self.button(
                                    "watch-add",
                                    s.t("automation-watch-add"),
                                    false,
                                    cx,
                                    |t, w, cx| t.choose_watch_folder(w, cx),
                                ))
                            })
                            .when(editing, |d| {
                                d.child(self.button(
                                    "watch-save",
                                    s.t("automation-watch-save"),
                                    false,
                                    cx,
                                    |t, w, cx| t.save_watch_edit(w, cx),
                                ))
                                .child(self.text_button(
                                    "watch-cancel",
                                    s.t("automation-watch-cancel"),
                                    false,
                                    cx,
                                    |t, w, cx| t.finish_watch_form(w, cx),
                                ))
                            }),
                    )
            }));

        let add_button = self
            .button(
                "window-add",
                s.t("automation-window-add"),
                false,
                cx,
                |t, _, cx| t.submit_window(cx),
            )
            .h(px(32.));
        let presets: Vec<_> = DaysPreset::ALL
            .iter()
            .map(|&p| {
                let sel = u_form.days == p;
                self.chip(("days", p as usize), Role::Button, s.t(p.label_id()), sel)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(u) = &mut this.auto_ui {
                            u.form.days = p;
                        }
                        cx.notify();
                    }))
            })
            .collect();

        let add_form = self.auto_ui.as_ref().map(move |u| {
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(self.field_label(s.t("automation-window-days")))
                        .child(div().flex().gap(px(8.)).children(presets)),
                )
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap(px(12.))
                        .child(
                            div()
                                .w(px(110.))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(self.field_label(s.t("automation-window-from")))
                                .child(
                                    Input::new(&u.from).aria_label(s.t("automation-window-from")),
                                ),
                        )
                        .child(
                            div()
                                .w(px(110.))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(self.field_label(s.t("automation-window-to")))
                                .child(Input::new(&u.to).aria_label(s.t("automation-window-to"))),
                        )
                        .child(
                            div()
                                .w(px(170.))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(self.field_label(s.t("automation-window-cap-label")))
                                .child(
                                    Input::new(&u.cap)
                                        .aria_label(s.t("automation-window-cap-label")),
                                ),
                        )
                        .child(add_button),
                )
                .when_some(error.clone(), |d, e| {
                    d.child(
                        div()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(c.danger)
                            .child(e),
                    )
                })
        });

        let (um, op) = (input.default_unmetered, input.default_on_power);
        let default_row = |id: &'static str, on: bool, label: String, next: (bool, bool)| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(10.))
                .h(px(32.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.set_defaults(next.0, next.1, cx)))
                .child(self.checkbox((id, 0usize), on, label.clone()))
                .child(div().text_size(px(14.)).child(label))
        };

        self.panel()
            .flex_1()
            .min_w_0()
            .child(
                div().px(px(theme::SPACE_6)).pt(px(28.)).pb(px(16.)).child(
                    div()
                        .id("automation-title")
                        .role(Role::Heading)
                        .aria_label(s.t("automation-title"))
                        .text_size(px(26.))
                        .line_height(px(32.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(s.t("automation-title")),
                ),
            )
            .child(
                div()
                    .id("automation-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .px(px(theme::SPACE_6))
                    .pb(px(32.))
                    .child(
                        div()
                            .max_w(px(720.))
                            .flex()
                            .flex_col()
                            .gap(px(14.))
                            .child(
                                self.card()
                                    .p(px(20.))
                                    .gap(px(12.))
                                    .child(self.section_title(s.t("automation-window-title")))
                                    .child(self.help_text(s.t("automation-window-help")))
                                    .child(windows)
                                    .when_some(vm.window_status.clone(), |d, t| {
                                        d.child(self.help_text(t))
                                    })
                                    .when_some(vm.cap_now.clone(), |d, t| {
                                        d.child(self.help_text(t))
                                    })
                                    .children(vm.notes.iter().map(|n| self.help_text(n.clone())))
                                    .children(add_form),
                            )
                            .child(
                                self.card()
                                    .p(px(20.))
                                    .gap(px(8.))
                                    .child(self.section_title(s.t("automation-defaults-title")))
                                    .child(default_row(
                                        "default-unmetered",
                                        um,
                                        s.t("automation-defaults-unmetered"),
                                        (!um, op),
                                    ))
                                    .child(default_row(
                                        "default-power",
                                        op,
                                        s.t("automation-defaults-power"),
                                        (um, !op),
                                    )),
                            )
                            .child(
                                self.card()
                                    .p(px(20.))
                                    .gap(px(12.))
                                    .child(self.section_title(s.t("automation-watch-title")))
                                    .child(self.help_text(s.t("automation-watch-help")))
                                    .child(watch),
                            ),
                    ),
            )
    }

    /// The "When" part of the add dialog (and of the details pane's editor): Now / At a
    /// time / In the download window, a time field, and the two conditions.
    pub(super) fn when_section(&self, target: SchedTarget, cx: &mut Context<Self>) -> Div {
        let s = self.p.strings();
        let (sch, at): (&Schedule, &Entity<InputState>) = match target {
            SchedTarget::Add => match &self.add {
                Some(a) => (a.form.schedule(), &a.at),
                None => return div(),
            },
            SchedTarget::Job => match &self.job_sched {
                Some(j) => (&j.schedule, &j.at),
                None => return div(),
            },
        };
        let p = if target == SchedTarget::Add {
            ""
        } else {
            "job-"
        };
        let id_of = |base: &'static str| -> SharedString { format!("{p}{base}").into() };
        let choice = |base: &'static str, w: When, label: String| {
            let sel = sch.when() == w;
            self.chip(
                id_of(base),
                Role::RadioButton,
                SharedString::from(label.clone()),
                sel,
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some((sch, at)) = this.sched_mut(target) {
                    sch.set_when(w);
                    if w == When::At {
                        at.update(cx, |s, cx| s.focus(window, cx));
                    }
                }
                cx.notify();
            }))
        };
        let check = |base: &'static str, on: bool, label: String, which: u8| {
            div()
                .id(id_of(base))
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some((sch, _)) = this.sched_mut(target) {
                        if which == 0 {
                            sch.set_unmetered(!sch.unmetered());
                        } else {
                            sch.set_on_power(!sch.on_power());
                        }
                    }
                    cx.notify();
                }))
                .child(self.checkbox((id_of(base), 0usize), on, label.clone()))
                .child(div().text_size(px(13.)).child(label))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(self.field_label(s.t("add-when")))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(choice("when-now", When::Now, s.t("add-when-now")))
                    .child(choice("when-at", When::At, s.t("add-when-at")))
                    .when(sch.when() == When::At, |d| {
                        d.child(
                            div()
                                .w(px(88.))
                                .child(Input::new(at).aria_label(s.t("add-when-at"))),
                        )
                    })
                    .child(choice("when-window", When::Window, s.t("add-when-window"))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(24.))
                    .child(check(
                        "only-unmetered",
                        sch.unmetered(),
                        s.t("add-only-unmetered"),
                        0,
                    ))
                    .child(check(
                        "only-power",
                        sch.on_power(),
                        s.t("add-only-power"),
                        1,
                    )),
            )
    }

    /// The schedule being edited for `target` and its time field.
    fn sched_mut(&mut self, target: SchedTarget) -> Option<(&mut Schedule, Entity<InputState>)> {
        match target {
            SchedTarget::Add => self
                .add
                .as_mut()
                .map(|a| (a.form.schedule_mut(), a.at.clone())),
            SchedTarget::Job => self
                .job_sched
                .as_mut()
                .map(|j| (&mut j.schedule, j.at.clone())),
        }
    }

    // ---- "Change when it starts" in the details pane ------------------------------------

    /// Open the editor for the selected job and ask the daemon for its current schedule.
    fn start_schedule_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.p.selected() else { return };
        let Some(key) = self.p.key_of(id).cloned() else {
            return;
        };
        let ph = self.p.strings().t("add-when-time-placeholder");
        let at = cx.new(|cx| InputState::new(window, cx).placeholder(ph));
        let sub = cx.subscribe(&at, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change)
                && let Some(j) = &mut this.job_sched
            {
                j.schedule.set_at_text(input.read(cx).value().to_string());
            }
        });
        let _ = self.cmd_tx.send(Cmd::LoadJobSchedule(key.clone()));
        self.job_sched = Some(JobSched {
            id,
            key,
            schedule: Schedule::default(),
            at,
            fill_at: None,
            error: None,
            _sub: sub,
        });
        cx.notify();
    }

    /// The daemon's answer: show what the job has now.
    pub(super) fn on_job_schedule(&mut self, key: &str, auto: Option<&JobAutomation>) {
        let Some(j) = self.job_sched.as_mut().filter(|j| j.key == key) else {
            return;
        };
        let a = auto.cloned().unwrap_or_default();
        let mut sch = Schedule::with_defaults(a.unmetered, a.on_power);
        if let Some(ms) = a.start_at_ms {
            if let Ok(t) = jiff::Timestamp::from_millisecond(ms) {
                let off = i64::from(jiff::tz::TimeZone::system().to_offset(t).seconds());
                let mins = (ms.div_euclid(1000) + off).rem_euclid(86_400) / 60;
                let text = format!("{:02}:{:02}", mins / 60, mins % 60);
                sch.set_at_text(text.clone());
                j.fill_at = Some(text);
            }
            sch.set_when(When::At);
        } else if !matches!(a.window, ndm_types::automation::JobWindow::None) {
            sch.set_when(When::Window);
        }
        j.schedule = sch;
    }

    /// Put the loaded time into the field (needs the window, so it happens while drawing).
    pub(super) fn sync_job_sched(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(j) = &mut self.job_sched
            && let Some(text) = j.fill_at.take()
        {
            j.at.update(cx, |s, cx| s.set_value(text, window, cx));
        }
    }

    fn save_schedule_edit(&mut self, cx: &mut Context<Self>) {
        let strings = self.p.strings();
        let Some(j) = &mut self.job_sched else { return };
        match j.schedule.request(strings) {
            Ok(req) => {
                let _ = self.cmd_tx.send(Cmd::SetJobSchedule {
                    key: j.key.clone(),
                    schedule: req,
                });
                self.job_sched = None;
            }
            Err(e) => j.error = Some(e),
        }
        cx.notify();
    }

    /// The editor, or the button that opens it, for a download that has not started or is paused.
    pub(super) fn schedule_editor(&self, cx: &mut Context<Self>) -> Option<Div> {
        let s = self.p.strings();
        let id = self.p.selected()?;
        let job = self.p.job(id)?;
        if !matches!(
            job.input.state,
            ndm_view::StateInput::Queued
                | ndm_view::StateInput::Waiting(_)
                | ndm_view::StateInput::Paused
        ) {
            return None;
        }
        let editing = self.job_sched.as_ref().filter(|j| j.id == id);
        let Some(j) = editing else {
            return Some(div().flex().child(self.text_button(
                "edit-when",
                s.t("details-edit-when"),
                false,
                cx,
                |t, w, cx| t.start_schedule_edit(w, cx),
            )));
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(self.when_section(SchedTarget::Job, cx))
                .children(j.error.clone().map(|e| {
                    div()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .text_color(self.c.danger)
                        .child(e)
                }))
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .child(self.button(
                            "edit-when-save",
                            s.t("details-edit-when-save"),
                            false,
                            cx,
                            |t, _, cx| t.save_schedule_edit(cx),
                        ))
                        .child(self.text_button(
                            "edit-when-cancel",
                            s.t("details-edit-when-cancel"),
                            false,
                            cx,
                            |t, _, cx| {
                                t.job_sched = None;
                                cx.notify();
                            },
                        )),
                ),
        )
    }
}

/// Which "When" the section edits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SchedTarget {
    /// The add dialog's.
    Add,
    /// The selected job's (details pane).
    Job,
}

/// The details pane's schedule editor.
pub(super) struct JobSched {
    id: RowId,
    key: String,
    schedule: Schedule,
    at: Entity<InputState>,
    fill_at: Option<String>,
    error: Option<String>,
    _sub: Subscription,
}
