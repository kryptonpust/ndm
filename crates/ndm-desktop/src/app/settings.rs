//! The Settings page. All words, defaults and checks come from
//! `ndm_view::settings`; this file draws the page and forwards changes: to the
//! daemon (`PUT /settings`, through the bridge) or to this app's own settings file.

use ndm_types::torrent::SeedPolicy;
use ndm_view::{
    SeedMode, SettingsInput, SettingsVm, UpdateAction, UpdatesInput, parse_connections,
    parse_max_jobs, parse_minutes, parse_ratio_percent, parse_speed_mb,
};

use super::*;
use crate::bridge::SettingsPatch;

/// The torrent session's smallest limit (the daemon refuses less).
const MIN_TORRENT_BPS: u64 = 16_384;

/// State of the Settings page's fields.
pub(super) struct SettingsUi {
    max: Entity<InputState>,
    conn: Entity<InputState>,
    speed: Entity<InputState>,
    upload: Entity<InputState>,
    seed: Entity<InputState>,
    seed_mode: SeedMode,
    error: Option<String>,
    /// The daemon settings the fields were last filled from.
    synced: Option<Settings>,
    _subs: Vec<Subscription>,
}

/// Where NDM keeps its files (for the About section).
fn data_dir() -> String {
    if let Some(h) = std::env::var_os("NDM_HOME").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(h).display().to_string();
    }
    directories::ProjectDirs::from("dev", "ndm", "ndm")
        .map(|d| d.data_dir().display().to_string())
        .unwrap_or_default()
}

impl NdmApp {
    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Settings;
        if self.settings_ui.is_none() {
            let mk = |cx: &mut Context<Self>, window: &mut Window, ph: &str| {
                cx.new(|cx| InputState::new(window, cx).placeholder(ph.to_owned()))
            };
            let no_limit = self.p.strings().t("automation-window-cap-placeholder");
            let max = mk(cx, window, "4");
            let conn = mk(cx, window, "8");
            let speed = mk(cx, window, &no_limit);
            let upload = mk(cx, window, &no_limit);
            let seed = mk(cx, window, "");
            let mut subs = Vec::new();
            for (which, input) in [
                (0u8, &max),
                (1, &conn),
                (2, &speed),
                (3, &upload),
                (4, &seed),
            ] {
                subs.push(cx.subscribe_in(
                    input,
                    window,
                    move |this, _, ev: &InputEvent, _window, cx| {
                        if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                            this.apply_field(which, cx);
                        }
                    },
                ));
            }
            self.settings_ui = Some(SettingsUi {
                max,
                conn,
                speed,
                upload,
                seed,
                seed_mode: SeedMode::Off,
                error: None,
                synced: None,
                _subs: subs,
            });
        }
        let _ = self.cmd_tx.send(Cmd::LoadSystem);
        self.sync_settings_inputs(window, cx);
        cx.notify();
    }

    /// Fill the fields from the daemon's settings when they changed (and are not being edited).
    pub(super) fn sync_settings_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(now) = self.settings.clone() else {
            return;
        };
        let Some(u) = &mut self.settings_ui else {
            return;
        };
        if u.synced.as_ref() == Some(&now) {
            return;
        }
        u.synced = Some(now.clone());
        let input = self.settings_input();
        let vm = input.view(self.p.strings());
        let Some(u) = &mut self.settings_ui else {
            return;
        };
        u.seed_mode = vm.seed_mode;
        for (entity, text) in [
            (&u.max, vm.max_text),
            (&u.conn, vm.connections_text),
            (&u.speed, vm.speed_text),
            (&u.upload, vm.upload_text),
            (&u.seed, vm.seed_value_text),
        ] {
            if !entity.read(cx).focus_handle(cx).is_focused(window) {
                entity.update(cx, |s, cx| s.set_value(text, window, cx));
            }
        }
    }

    pub(super) fn settings_input(&self) -> SettingsInput {
        let s = self.settings.clone().unwrap_or_default();
        let system_dir = self.default_folder();
        SettingsInput {
            download_dir: s.default_download_dir.clone(),
            system_download_dir: system_dir,
            max_jobs: s.max_concurrent_jobs,
            connections: s.default_policy.connections,
            speed_bps: s.global_bytes_per_sec,
            seed_ratio_percent: s.torrent.seed.ratio_percent,
            seed_minutes: s.torrent.seed.minutes,
            upload_bps: s.torrent.upload_limit_bps,
            start_at_login: self.login,
            show_tray: self.app_settings.show_tray,
            start_hidden: self.app_settings.start_hidden,
            ask_before_adding: self.app_settings.ask_before_adding,
            links: self.system.links.clone(),
            check_site_manifest: s.checks.site_manifest,
            check_checksum_files: s.checks.checksum_files,
            compute_hashes: s.checks.compute_hashes,
            update_yt_dlp: Some(s.update_yt_dlp),
            updates: self
                .update_prefs
                .as_ref()
                .map(|(auto, channel)| UpdatesInput {
                    auto: *auto,
                    channel: channel.clone(),
                    state: self.update.clone(),
                }),
            browsers: self.system.browsers.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            data_dir: data_dir(),
        }
    }

    /// The steps for loading the extension by hand, with what has to be copied.
    fn browser_steps(&self, i: usize, s: &ndm_view::StepsVm, cx: &mut Context<Self>) -> Div {
        let c = self.c;
        let value = |text: &str| {
            div()
                .font_family(theme::FONT_MONO)
                .text_size(px(12.))
                .line_height(px(18.))
                .text_color(c.ink)
                .child(text.to_owned())
        };
        let copy = |id: &'static str, label: &str, text: &str, cx: &mut Context<Self>| {
            let text = text.to_owned();
            self.button((id, i), label.to_owned(), false, cx, move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            })
        };
        let step = |n: usize| {
            div()
                .text_size(px(14.))
                .line_height(px(20.))
                .children(s.lines.get(n).cloned())
        };
        let folder = std::path::PathBuf::from(&s.folder);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pb(px(8.))
            .child(step(0))
            .child(value(&s.page))
            .child(
                div()
                    .flex()
                    .child(copy("browser-copy-page", &s.copy_page, &s.page, cx)),
            )
            .child(step(1))
            .child(step(2))
            .child(value(&s.folder))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(copy("browser-copy-folder", &s.copy_folder, &s.folder, cx))
                    .child(self.button(
                        ("browser-show-folder", i),
                        s.show_folder.clone(),
                        false,
                        cx,
                        move |_, _, _| {
                            let _ = opener::reveal(&folder);
                        },
                    )),
            )
    }

    fn patch(&mut self, p: SettingsPatch, cx: &mut Context<Self>) {
        if let Some(u) = &mut self.settings_ui {
            u.error = None;
        }
        let _ = self.cmd_tx.send(Cmd::UpdateSettings(p));
        cx.notify();
    }

    /// A field lost focus or got Enter: check it and send it when it changed.
    fn apply_field(&mut self, which: u8, cx: &mut Context<Self>) {
        let Some(u) = &self.settings_ui else { return };
        let strings = self.p.strings();
        let cur = self.settings.clone().unwrap_or_default();
        let text = |e: &Entity<InputState>| e.read(cx).value().to_string();
        let mut patch = SettingsPatch::default();
        let outcome: Result<bool, String> = match which {
            0 => parse_max_jobs(&text(&u.max), strings).map(|n| {
                patch.max_jobs = Some(n);
                n != cur.max_concurrent_jobs
            }),
            1 => parse_connections(&text(&u.conn), strings).map(|n| {
                patch.connections = Some(n);
                n != cur.default_policy.connections
            }),
            2 => parse_speed_mb(&text(&u.speed), 1, strings).map(|v| {
                patch.speed = Some(v);
                v != cur.global_bytes_per_sec
            }),
            3 => parse_speed_mb(&text(&u.upload), MIN_TORRENT_BPS, strings).map(|v| {
                let v = v.and_then(|b| u32::try_from(b).ok());
                patch.upload = Some(v);
                v != cur.torrent.upload_limit_bps
            }),
            _ => match u.seed_mode {
                SeedMode::Off => Ok(false),
                SeedMode::Ratio => parse_ratio_percent(&text(&u.seed), strings).map(|p| {
                    let seed = SeedPolicy {
                        ratio_percent: Some(p),
                        minutes: None,
                    };
                    patch.seed = Some(seed);
                    seed != cur.torrent.seed
                }),
                SeedMode::Time => parse_minutes(&text(&u.seed), strings).map(|m| {
                    let seed = SeedPolicy {
                        ratio_percent: None,
                        minutes: Some(m),
                    };
                    patch.seed = Some(seed);
                    seed != cur.torrent.seed
                }),
            },
        };
        match outcome {
            Ok(true) => self.patch(patch, cx),
            Ok(false) => {}
            Err(e) => {
                if let Some(u) = &mut self.settings_ui {
                    u.error = Some(e);
                }
                cx.notify();
            }
        }
    }

    fn set_seed_mode(&mut self, mode: SeedMode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(u) = &mut self.settings_ui else {
            return;
        };
        u.seed_mode = mode;
        u.error = None;
        match mode {
            SeedMode::Off => self.patch(
                SettingsPatch {
                    seed: Some(SeedPolicy::default()),
                    ..Default::default()
                },
                cx,
            ),
            SeedMode::Ratio | SeedMode::Time => {
                let start = if mode == SeedMode::Ratio { "1" } else { "60" };
                let seed = u.seed.clone();
                seed.update(cx, |s, cx| s.set_value(start, window, cx));
                self.apply_field(4, cx);
            }
        }
        cx.notify();
    }

    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        let checks = self.settings.clone().unwrap_or_default().checks;
        match id {
            "check-site" => {
                let v = ndm_proto::ChecksSettings {
                    site_manifest: !checks.site_manifest,
                    ..checks
                };
                self.patch(
                    SettingsPatch {
                        checks: Some(v),
                        ..Default::default()
                    },
                    cx,
                );
                return;
            }
            "check-sums" => {
                let v = ndm_proto::ChecksSettings {
                    checksum_files: !checks.checksum_files,
                    ..checks
                };
                self.patch(
                    SettingsPatch {
                        checks: Some(v),
                        ..Default::default()
                    },
                    cx,
                );
                return;
            }
            "check-hash" => {
                let v = ndm_proto::ChecksSettings {
                    compute_hashes: !checks.compute_hashes,
                    ..checks
                };
                self.patch(
                    SettingsPatch {
                        checks: Some(v),
                        ..Default::default()
                    },
                    cx,
                );
                return;
            }
            "yt-dlp" => {
                let on = self.settings.clone().unwrap_or_default().update_yt_dlp;
                self.patch(
                    SettingsPatch {
                        update_yt_dlp: Some(!on),
                        ..Default::default()
                    },
                    cx,
                );
                return;
            }
            "update-auto" => {
                let on = self.update_prefs.as_ref().is_some_and(|p| !p.0);
                self.send_update(crate::updates::UpdateCmd::SetAuto(on), cx);
                return;
            }
            _ => {}
        }
        match id {
            "login" => {
                let want = !self.login;
                self.login = want;
                let _ = self.cmd_tx.send(Cmd::StartAtLogin(want));
            }
            "tray" => self.app_settings.show_tray = !self.app_settings.show_tray,
            "hidden" => self.app_settings.start_hidden = !self.app_settings.start_hidden,
            "ask" => self.app_settings.ask_before_adding = !self.app_settings.ask_before_adding,
            _ => {}
        }
        if id != "login"
            && let Err(e) = self.app_settings.save()
        {
            self.toast = Some(e);
        }
        self.push_tray();
        cx.notify();
    }

    fn send_update(&mut self, cmd: crate::updates::UpdateCmd, cx: &mut Context<Self>) {
        let _ = self.cmd_tx.send(Cmd::Update(cmd));
        cx.notify();
    }

    fn choose_download_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start = self.default_folder();
        let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
        std::thread::spawn(move || {
            let mut d = rfd::FileDialog::new().set_title("Choose folder");
            if !start.is_empty() {
                d = d.set_directory(&start);
            }
            let _ = tx.send(d.pick_folder().map(|p| p.display().to_string()));
        });
        cx.spawn_in(window, async move |this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(Some(path)) => {
                        this.update(cx, |t, cx| {
                            t.patch(
                                SettingsPatch {
                                    download_dir: Some(Some(path)),
                                    ..Default::default()
                                },
                                cx,
                            );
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

    /// The common frame of a full-width page: title, then a scrolling column.
    pub(super) fn page_shell(
        &self,
        id: &'static str,
        title: String,
        header_right: Option<AnyElement>,
        body: impl IntoElement,
    ) -> Div {
        self.panel()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .px(px(theme::SPACE_6))
                    .pt(px(28.))
                    .pb(px(16.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id(id)
                            .role(Role::Heading)
                            .aria_label(title.clone())
                            .text_size(px(26.))
                            .line_height(px(32.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .children(header_right),
            )
            .child(body)
    }

    fn toggle_row(
        &self,
        t: &ndm_view::settings::ToggleVm,
        n: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = t.id;
        let enabled = t.enabled;
        div()
            .id(("toggle", n))
            .flex()
            .items_start()
            .gap(px(10.))
            .py(px(6.))
            .when(enabled, |d| d.cursor_pointer())
            .when(!enabled, |d| d.opacity(0.5))
            .on_click(cx.listener(move |this, _, _, cx| {
                if enabled {
                    this.toggle(id, cx);
                }
            }))
            .child(
                div()
                    .pt(px(2.))
                    .child(self.checkbox(("toggle-box", n), t.on, t.label.clone())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_size(px(14.)).child(t.label.clone()))
                    .children(t.help.clone().map(|h| self.help_text(h))),
            )
    }

    fn labelled_input(&self, label: String, input: &Entity<InputState>, w: f32) -> Div {
        div()
            .w(px(w))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(self.field_label(label.clone()))
            .child(Input::new(input).aria_label(label))
    }

    fn section(&self, title: String) -> Div {
        self.card()
            .p(px(20.))
            .gap(px(10.))
            .child(self.section_title(title))
    }

    /// The Settings page, in place of the list and the details pane.
    pub(super) fn settings_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.c;
        let s = self.p.strings();
        let vm: SettingsVm = self.settings_input().view(s);
        let Some(u) = self.settings_ui.as_ref() else {
            return self.page_shell("settings-title", vm.title, None, div());
        };

        let general = self.section(vm.general_title.clone()).children(
            vm.general
                .iter()
                .enumerate()
                .map(|(n, t)| self.toggle_row(t, n, cx)),
        );

        let downloads = self
            .section(vm.downloads_title.clone())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(self.field_label(vm.folder_label.clone()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .id("settings-folder")
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(14.))
                                    .child(vm.folder_value.clone()),
                            )
                            .child(self.button(
                                "settings-folder-choose",
                                vm.folder_button.clone(),
                                false,
                                cx,
                                |t, w, cx| t.choose_download_folder(w, cx),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(16.))
                    .child(self.labelled_input(vm.max_label.clone(), &u.max, 200.))
                    .child(self.labelled_input(vm.connections_label.clone(), &u.conn, 200.))
                    .child(self.labelled_input(vm.speed_label.clone(), &u.speed, 200.)),
            )
            .child(self.help_text(vm.speed_help.clone()))
            .children(
                vm.checks
                    .iter()
                    .enumerate()
                    .map(|(n, t)| self.toggle_row(t, 100 + n, cx)),
            );

        let seed_modes: Vec<_> = [SeedMode::Off, SeedMode::Ratio, SeedMode::Time]
            .into_iter()
            .enumerate()
            .map(|(i, m)| {
                let sel = u.seed_mode == m;
                self.chip(
                    ("seed-mode", i),
                    Role::RadioButton,
                    vm.seed_labels[i].clone(),
                    sel,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_seed_mode(m, window, cx);
                }))
            })
            .collect();
        let torrents = self
            .section(vm.torrents_title.clone())
            .child(self.help_text(vm.seed_help.clone()))
            .child(div().flex().gap(px(8.)).children(seed_modes))
            .when(u.seed_mode != SeedMode::Off, |d| {
                let label = match u.seed_mode {
                    SeedMode::Ratio => s.t("settings-seed-ratio-value"),
                    _ => s.t("settings-seed-time-value"),
                };
                d.child(self.labelled_input(label, &u.seed, 200.))
            })
            .child(self.labelled_input(vm.upload_label.clone(), &u.upload, 200.))
            .child(self.help_text(vm.port_note.clone()));

        let automation = self
            .section(vm.automation_title.clone())
            .child(self.help_text(vm.automation_text.clone()))
            .child(div().flex().child(self.button(
                "settings-open-automation",
                vm.automation_button.clone(),
                false,
                cx,
                |t, w, cx| t.open_automation(w, cx),
            )));

        let browsers = self
            .section(vm.browser_title.clone())
            .child(self.help_text(vm.browser_help.clone()))
            .children(vm.browsers_loading.clone().map(|t| self.help_text(t)))
            .children(vm.browsers.iter().enumerate().map(|(i, b)| {
                let key = b.key.clone();
                let install = !b.added;
                let line = div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .min_h(px(44.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(14.)).child(b.name.clone()))
                            .child(self.help_text(b.status.clone())),
                    )
                    .children(b.update.clone().map(|label| {
                        let key = b.key.clone();
                        self.button(("browser-update", i), label, true, cx, move |t, _, _| {
                            let _ = t.cmd_tx.send(Cmd::NativeHost {
                                browser: key.clone(),
                                install: true,
                            });
                        })
                    }))
                    .children(b.button.clone().map(|label| {
                        self.button(("browser", i), label, false, cx, move |t, _, _| {
                            let _ = t.cmd_tx.send(Cmd::NativeHost {
                                browser: key.clone(),
                                install,
                            });
                        })
                    }));
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .py(px(4.))
                    .px(px(12.))
                    .border_1()
                    .border_color(c.line)
                    .rounded(px(theme::RADIUS_SM))
                    .child(line)
                    .children(b.steps.as_ref().map(|s| self.browser_steps(i, s, cx)))
            }));

        let links = self
            .section(vm.links_title.clone())
            .child(self.help_text(vm.links_help.clone()))
            .child(div().text_size(px(14.)).child(vm.links_status.clone()))
            .when(vm.links_button_enabled, |d| {
                d.child(div().flex().child(self.button(
                    "settings-make-default",
                    vm.links_button.clone(),
                    false,
                    cx,
                    |t, _, _| {
                        let _ = t.cmd_tx.send(Cmd::MakeDefault);
                    },
                )))
            });

        let up = &vm.updates;
        let mut updates = self.section(up.title.clone()).child(
            div()
                .id("settings-updates")
                .text_size(px(14.))
                .when(up.tone == ndm_view::Tone::Danger, |d| {
                    d.text_color(c.danger)
                })
                .when(up.tone == ndm_view::Tone::Muted, |d| {
                    d.text_color(c.ink_muted)
                })
                .child(up.status.clone()),
        );
        if up.set_up {
            let channels: Vec<_> = up
                .channels
                .iter()
                .enumerate()
                .map(|(i, ch)| {
                    let id = ch.id;
                    let sel = ch.selected;
                    self.chip(
                        ("update-channel", i),
                        Role::RadioButton,
                        ch.label.clone(),
                        sel,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send_update(crate::updates::UpdateCmd::SetChannel(id.to_owned()), cx);
                    }))
                })
                .collect();
            let enabled = up.check_enabled;
            let check = self
                .button(
                    "settings-update-check",
                    up.check_label.clone(),
                    false,
                    cx,
                    |this, _, cx| this.send_update(crate::updates::UpdateCmd::Check, cx),
                )
                .when(!enabled, |d| d.opacity(0.5));
            let action = up.action.clone().map(|(a, label)| {
                self.button(
                    "settings-update-action",
                    label,
                    true,
                    cx,
                    move |this, _, cx| {
                        let cmd = match a {
                            UpdateAction::Restart => crate::updates::UpdateCmd::Restart,
                            _ => crate::updates::UpdateCmd::Install,
                        };
                        this.send_update(cmd, cx);
                    },
                )
            });
            updates = updates
                .children(up.auto.iter().map(|t| self.toggle_row(t, 200, cx)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(self.field_label(up.channel_label.clone()))
                        .child(div().flex().gap(px(8.)).children(channels)),
                )
                .child(div().flex().gap(px(8.)).child(check).children(action));
        }

        let data_dir = vm.about.data_dir.clone();
        let about = self
            .section(vm.about.title.clone())
            .child(
                div()
                    .text_size(px(14.))
                    .child(vm.about.version_line.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(self.field_label(vm.about.data_label.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .child(vm.about.data_dir.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(self.button(
                        "settings-open-data",
                        vm.about.data_button.clone(),
                        false,
                        cx,
                        move |_, _, _| {
                            let _ = opener::open(&data_dir);
                        },
                    ))
                    .child(self.button(
                        "settings-licences",
                        format!("{} ({})", vm.about.licences_label, vm.about.licence),
                        false,
                        cx,
                        move |_, _, _| {
                            if let Err(e) = open_licences() {
                                tracing::warn!("cannot show the licences: {e}");
                            }
                        },
                    )),
            );

        let body = div()
            .id("settings-scroll")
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
                    .child(general)
                    .child(downloads)
                    .children(u.error.clone().map(|e| {
                        div()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(c.danger)
                            .child(e)
                    }))
                    .child(torrents)
                    .child(automation)
                    .child(browsers)
                    .child(links)
                    .child(updates)
                    .child(about),
            );
        self.page_shell("settings-title", vm.title, None, body)
    }
}

/// Opens the GPL and the licences of everything NDM contains, as a text file: they are part of
/// the program, so they can be read without a connection.
fn open_licences() -> std::io::Result<()> {
    const TEXT: &str = include_str!("../../../../packaging/licences.txt");
    let dir = std::env::temp_dir().join(format!("ndm-licences-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("NDM licences.txt");
    std::fs::write(&file, TEXT)?;
    opener::open(&file).map_err(std::io::Error::other)
}
