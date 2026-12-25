//! The Devices page: letting a device in, joining one, what the others download. Words and
//! state come from `ndm_view::devices`; this file draws and forwards.

use std::collections::BTreeMap;

use ndm_proto::{DeviceJobs, DeviceList, DeviceSettings, FetchState, FetchView, PairingView, Role};
use ndm_view::{
    DeviceVm, DevicesVm, RemoteRowVm, devices_vm, help_line, own_help_notes, pair_vm, remote_rows,
    role_label,
};

use super::*;
use crate::bridge::{DeviceCmd, DeviceMsg};

/// Where the phone app is offered.
const GET_PHONE: &str = "https://kryptonpust.github.io/ndm/#android";
/// The same place, short enough to type.
const GET_SHORT: &str = "kryptonpust.github.io/ndm";

/// Everything about devices, as last heard.
#[derive(Default)]
pub(super) struct Devices {
    list: DeviceList,
    settings: DeviceSettings,
    jobs: Vec<DeviceJobs>,
    pairing: Option<PairingView>,
    /// The code was just copied.
    copied: bool,
    copies: BTreeMap<String, FetchView>,
    code: Option<Entity<InputState>>,
    /// The device whose dialog is open, with its name field.
    edit: Option<(String, Entity<InputState>)>,
}

impl Devices {
    /// Something of it is on screen that goes stale.
    pub fn is_pairing(&self) -> bool {
        self.pairing.is_some()
    }
}

/// A QR code, black on white in both themes: scanners expect that.
fn qr(text: &str, size: f32) -> Option<Div> {
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::L).ok()?;
    let n = code.width();
    let dark: Vec<bool> = code
        .to_colors()
        .into_iter()
        .map(|c| c == qrcode::Color::Dark)
        .collect();
    let paint = move |b: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
        let step = f32::from(b.size.width) / n as f32;
        for (y, row) in dark.chunks(n).enumerate() {
            let mut x = 0;
            while x < n {
                let len = row[x..].iter().take_while(|d| **d).count();
                if len > 0 {
                    // A hair wider than it is, or lines show between the rows.
                    let at = point(
                        b.origin.x + px(x as f32 * step),
                        b.origin.y + px(y as f32 * step),
                    );
                    let size = size_of(len as f32 * step, step + 0.3);
                    window.paint_quad(fill(Bounds::new(at, size), black()));
                }
                x += len.max(1);
            }
        }
    };
    Some(
        div()
            .p(px(14.))
            .rounded(px(theme::RADIUS_MD))
            .bg(white())
            .child(canvas(|_, _, _| (), paint).size(px(size))),
    )
}

fn size_of(w: f32, h: f32) -> Size<Pixels> {
    size(px(w), px(h))
}

impl NdmApp {
    pub(super) fn send_device(&self, c: DeviceCmd) {
        let _ = self.cmd_tx.send(Cmd::Devices(c));
    }

    pub(super) fn open_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Devices;
        self.note = None;
        if self.devices.code.is_none() {
            let hint = self.p.strings().t("devices-join-placeholder");
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
            cx.subscribe_in(
                &input,
                window,
                |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => this.join_devices(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            )
            .detach();
            self.devices.code = Some(input);
        }
        self.send_device(DeviceCmd::Load { jobs: true });
        cx.notify();
    }

    pub(super) fn on_devices(&mut self, m: DeviceMsg, cx: &mut Context<Self>) {
        match m {
            DeviceMsg::Loaded {
                list,
                settings,
                jobs,
            } => {
                self.devices.list = list;
                self.devices.settings = settings;
                if let Some(j) = jobs {
                    self.devices.jobs = j;
                } else if !self.devices.list.enabled {
                    self.devices.jobs.clear();
                }
            }
            DeviceMsg::Pairing(p) => {
                // The person closed the dialog meanwhile.
                if self.devices.pairing.is_some() || p.as_ref().is_some_and(|p| p.offering) {
                    self.devices.pairing = p;
                }
            }
            DeviceMsg::Copy(f) => {
                self.devices.copies.insert(f.id.clone(), f);
            }
        }
        cx.notify();
    }

    /// Every few seconds while something about devices is on screen.
    pub(super) fn refresh_devices(&self) {
        if self.page == Page::Devices || self.add.is_some() {
            self.send_device(DeviceCmd::Load {
                jobs: self.page == Page::Devices,
            });
        }
    }

    /// Another device is paired with this one, there or not.
    pub(super) fn has_other_devices(&self) -> bool {
        ndm_view::has_other_devices(&self.devices.list)
    }

    fn devices_view(&self) -> DevicesVm {
        devices_vm(&self.devices.list, self.p.strings(), &self.view_ctx())
    }

    /// The devices a download can be started on, besides this one.
    pub(super) fn download_targets(&self) -> Vec<DeviceVm> {
        let mut v = self.devices_view().devices;
        v.retain(|d| d.takes_downloads);
        v
    }

    fn join_devices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.devices.code.clone() else {
            return;
        };
        let code = input.read(cx).value().trim().to_owned();
        if code.is_empty() {
            return;
        }
        self.devices.pairing = Some(PairingView {
            state: ndm_proto::PairingState::Waiting,
            offering: false,
            code: None,
            expires_at_ms: 0,
            confirmation: None,
            peer: None,
            error: None,
        });
        self.toast = None;
        self.send_device(DeviceCmd::Join(code));
        // It is a secret and works once.
        input.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn start_pairing(&mut self, cx: &mut Context<Self>) {
        self.toast = None;
        self.devices.copied = false;
        self.send_device(DeviceCmd::Pair);
        cx.notify();
    }

    /// Escape and the closing buttons of both dialogs of this page. False: none was open.
    pub(super) fn close_device_dialogs(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.devices.pairing.is_some() || self.devices.edit.is_some();
        if let Some(p) = self.devices.pairing.take() {
            let over = pair_vm(&p, self.p.strings(), now_ms()).over;
            if !over {
                self.send_device(DeviceCmd::StopPairing);
            }
        }
        self.devices.edit = None;
        cx.notify();
        open
    }

    /// The dialog over the page, if one is open.
    pub(super) fn device_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(p) = &self.devices.pairing {
            return Some(self.pair_dialog(p, cx));
        }
        let (id, name) = self.devices.edit.as_ref()?;
        let d = self
            .devices_view()
            .devices
            .into_iter()
            .find(|d| d.id == *id)?;
        Some(self.edit_dialog(&d, name, cx))
    }

    fn pair_dialog(&self, p: &PairingView, cx: &mut Context<Self>) -> AnyElement {
        let c = self.c;
        let s = self.p.strings();
        let vm = pair_vm(p, s, now_ms());
        let ground = |x: Div| {
            x.rounded(px(theme::RADIUS_MD))
                .bg(c.surface0)
                .p(px(theme::SPACE_4))
        };
        let code = vm.code.clone().map(|code| {
            let left = vm.seconds_left.unwrap_or(0);
            let time = format!("{}:{:02}", left / 60, left % 60);
            let text = code.clone();
            let label = if self.devices.copied {
                s.t("pair-copied")
            } else {
                s.t("pair-copy")
            };
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(14.))
                .children(qr(&code, 220.))
                .child(self.icon_text_button(
                    "pair-copy",
                    Some("icons/copy.svg"),
                    label,
                    Look::Plain,
                    cx,
                    move |t, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        t.devices.copied = true;
                        cx.notify();
                    },
                ))
                .child(self.help_text(s.f("pair-expires", &[("time", time.into())])))
        });
        let digits = vm.digits.clone().map(|d| {
            ground(div())
                .flex()
                .justify_center()
                .text_size(px(40.))
                .line_height(px(48.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c.accent)
                .child(d)
        });
        let answer =
            |id: &'static str, label: &str, yes: bool, look: Look, cx: &mut Context<Self>| {
                self.icon_text_button(id, None, s.t(label), look, cx, move |t, _, cx| {
                    t.send_device(DeviceCmd::Answer(yes));
                    if !yes {
                        t.devices.pairing = None;
                    }
                    cx.notify();
                })
            };
        let buttons = div().flex().justify_end().gap(px(8.)).map(|d| {
            if vm.asks {
                d.child(answer("pair-no", "pair-no", false, Look::Plain, cx))
                    .child(answer("pair-yes", "pair-yes", true, Look::Primary, cx))
            } else {
                let label = if vm.over { "pair-close" } else { "add-cancel" };
                let look = if vm.over { Look::Primary } else { Look::Plain };
                d.child(self.icon_text_button(
                    "pair-close",
                    None,
                    s.t(label),
                    look,
                    cx,
                    |t, _, cx| {
                        t.close_device_dialogs(cx);
                    },
                ))
            }
        });
        let body = div()
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(
                div()
                    .text_size(px(14.))
                    .line_height(px(21.))
                    .text_color(if vm.failed { c.danger } else { c.ink_muted })
                    .child(vm.text),
            )
            .children(code)
            .children(digits)
            .child(buttons);
        self.dialog_shell(vm.title, body.into_any_element(), 460.)
            .into_any_element()
    }

    /// Name, role and removal of one device.
    fn edit_dialog(
        &self,
        d: &DeviceVm,
        name: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = self.p.strings();
        let roles = [Role::Member, Role::ReceiveOnly, Role::Admin];
        let chips: Vec<_> = roles
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                let id = d.id.clone();
                self.chip(
                    ("role", i),
                    gpui_kit::Role::RadioButton,
                    s.t(role_label(r)),
                    r == d.role_value,
                )
                .on_click(cx.listener(move |t, _, _, _| {
                    t.send_device(DeviceCmd::Change {
                        id: id.clone(),
                        name: None,
                        role: Some(r),
                    });
                }))
            })
            .collect();
        let (id, field, old) = (d.id.clone(), name.clone(), d.name.clone());
        let save = self.button(
            "device-save",
            s.t("pick-save"),
            true,
            cx,
            move |t, _, cx| {
                let new = field.read(cx).value().trim().to_owned();
                if !new.is_empty() && new != old {
                    t.send_device(DeviceCmd::Change {
                        id: id.clone(),
                        name: Some(new),
                        role: None,
                    });
                }
                t.close_device_dialogs(cx);
            },
        );
        let gone = (d.id.clone(), d.name.clone(), d.this);
        let remove = self.text_button(
            "device-remove",
            s.t(if d.this {
                "devices-leave"
            } else {
                "devices-remove"
            }),
            true,
            cx,
            move |t, _, cx| {
                t.devices.edit = None;
                t.confirm = Some(Confirm::Device {
                    id: gone.0.clone(),
                    name: gone.1.clone(),
                    this: gone.2,
                });
                cx.notify();
            },
        );
        let body = div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(Input::new(name).aria_label(d.name.clone()))
            .when(!d.this, |x| {
                x.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(div().flex().gap(px(8.)).children(chips))
                        .child(self.help_text(s.t(&format!("{}-help", role_label(d.role_value))))),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(remove)
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(self.text_button(
                                "device-cancel",
                                s.t("add-cancel"),
                                false,
                                cx,
                                |t, _, cx| {
                                    t.close_device_dialogs(cx);
                                },
                            ))
                            .child(save),
                    ),
            );
        self.dialog_shell(d.name.clone(), body.into_any_element(), 460.)
            .into_any_element()
    }

    /// "Remove server?" / "Disconnect this device?"
    pub(super) fn remove_device_dialog(
        &self,
        id: &str,
        name: &str,
        this: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = self.c;
        let s = self.p.strings();
        let (title, text, yes) = if this {
            (
                s.t("devices-leave-title"),
                s.t("devices-leave-body"),
                s.t("devices-leave"),
            )
        } else {
            (
                s.f("devices-remove-title", &[("name", name.into())]),
                s.t("devices-remove-body"),
                s.t("devices-remove"),
            )
        };
        let id = id.to_owned();
        let body = div()
            .flex()
            .flex_col()
            .gap(px(24.))
            .child(
                div()
                    .text_size(px(15.))
                    .line_height(px(22.))
                    .text_color(c.ink_muted)
                    .child(text),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(self.text_button(
                        "device-gone-no",
                        s.t("add-cancel"),
                        false,
                        cx,
                        |t, w, cx| t.close_dialogs(w, cx),
                    ))
                    .child(self.icon_text_button(
                        "device-gone-yes",
                        None,
                        yes,
                        Look::Danger,
                        cx,
                        move |t, w, cx| {
                            t.send_device(if this {
                                DeviceCmd::Leave
                            } else {
                                DeviceCmd::Remove(id.clone())
                            });
                            t.close_dialogs(w, cx);
                        },
                    )),
            );
        self.dialog_shell(title, body.into_any_element(), 440.)
            .into_any_element()
    }

    /// The phone app, for who has no phone connected.
    fn get_phone(&self) -> Div {
        let s = self.p.strings();
        self.card().p(px(20.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(20.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(self.section_title(s.t("devices-get-phone-title")))
                        .child(
                            self.help_text(
                                s.f("devices-get-phone", &[("address", GET_SHORT.into())]),
                            ),
                        ),
                )
                .children(qr(GET_PHONE, 112.).map(|q| q.flex_none())),
        )
    }

    /// The card at the foot of the sidebar: this device, the others, or how to connect one.
    pub(super) fn sidebar_devices(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let c = self.c;
        let s = self.p.strings();
        let vm = self.devices_view();
        let on = self.page == Page::Devices;
        let line = |i: usize, name: String, state: String, phone: bool, online: bool| {
            div()
                .id(("side-device", i))
                .role(gpui_kit::Role::ListItem)
                .aria_label(SharedString::from(format!("{name}, {state}")))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(icon(device_icon(phone), 18., c.ink_muted))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(name),
                )
                .child(div().size(px(7.)).flex_none().rounded_full().bg(if online {
                    c.ok
                } else {
                    c.line_strong
                }))
        };
        let mut lines: Vec<_> = vm
            .devices
            .iter()
            .take(4)
            .enumerate()
            .map(|(i, d)| line(i, d.name.clone(), d.status.clone(), d.phone, d.online))
            .collect();
        if lines.is_empty() {
            lines.push(line(
                0,
                s.t("sidebar-this-computer"),
                s.t("sidebar-this-computer-state"),
                false,
                true,
            ));
        }
        div()
            .id("sidebar-devices")
            .role(gpui_kit::Role::Button)
            .aria_label(s.t("devices-title"))
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(if on { c.accent } else { c.line })
            .bg(c.surface1)
            .cursor_pointer()
            .hover(|d| d.border_color(c.line_strong))
            .on_click(cx.listener(|t, _, w, cx| t.open_devices(w, cx)))
            .children(lines)
            .when(vm.devices.len() < 2, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(c.accent)
                        .child(icon("icons/plus.svg", 18., c.accent))
                        .child(s.t("sidebar-add-device")),
                )
            })
    }

    fn device_row(&self, i: usize, d: &DeviceVm, manage: bool, cx: &mut Context<Self>) -> Div {
        let c = self.c;
        let s = self.p.strings();
        let id = d.id.clone();
        let name = d.name.clone();
        div()
            .flex()
            .items_center()
            .gap(px(14.))
            .py(px(8.))
            .child(
                div()
                    .size(px(40.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(10.))
                    .bg(if d.online { c.accent_soft } else { c.surface2 })
                    .child(icon(
                        device_icon(d.phone),
                        20.,
                        if d.online { c.accent } else { c.ink_muted },
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(15.))
                            .line_height(px(21.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(d.name.clone()),
                    )
                    .child(self.help_text(format!("{} \u{b7} {}", d.status, d.role))),
            )
            .when(manage || d.this, |x| {
                x.child(self.icon_button(
                    ("device-edit", i),
                    "icons/more.svg",
                    s.t("action-more"),
                    cx,
                    move |t, w, cx| {
                        let input = cx.new(|cx| InputState::new(w, cx).default_value(name.clone()));
                        t.devices.edit = Some((id.clone(), input));
                        cx.notify();
                    },
                ))
            })
    }

    fn remote_row_el(&self, i: usize, r: &RemoteRowVm, cx: &mut Context<Self>) -> Div {
        let c = self.c;
        let s = self.p.strings();
        let copy = self
            .devices
            .copies
            .values()
            .find(|f| f.job_id.to_string() == r.key && f.device == r.device);
        let note = copy.map(|f| {
            let name = ("name", r.name.clone().into());
            match f.state {
                FetchState::Done => {
                    let dir = f.path.as_deref().map(std::path::Path::new);
                    let dir = dir
                        .and_then(|p| p.parent())
                        .map(|p| p.display().to_string());
                    let folder = ("folder", dir.unwrap_or_default().into());
                    (s.f("devices-copied", &[name, folder]), c.ok)
                }
                FetchState::Failed => {
                    let why = ("reason", f.error.clone().unwrap_or_default().into());
                    (s.f("devices-copy-failed", &[name, why]), c.danger)
                }
                _ => {
                    let share = format::percent(f.bytes_done, f.size.unwrap_or(0).max(1));
                    (
                        s.f("devices-copying", &[name, ("percent", share.into())]),
                        c.accent,
                    )
                }
            }
        });
        let running = copy
            .is_some_and(|f| matches!(f.state, FetchState::Connecting | FetchState::Transferring));
        let (device, job) = (r.device.clone(), r.key.clone());
        let toggle = r.pause.map(|pause| {
            let (path, label) = if pause {
                ("icons/pause.svg", "action-pause")
            } else {
                ("icons/play.svg", "action-resume")
            };
            let (device, job) = (device.clone(), job.clone());
            self.icon_button(
                ("remote-toggle", i),
                path,
                s.t(label),
                cx,
                move |t, _, _| {
                    t.send_device(DeviceCmd::Control {
                        device: device.clone(),
                        job: job.clone(),
                        pause,
                    });
                },
            )
        });
        let done = copy.is_some_and(|f| f.state == FetchState::Done);
        let get = (r.can_copy && !running && !done).then(|| {
            let (device, job) = (r.device.clone(), r.key.clone());
            self.icon_text_button(
                ("remote-copy", i),
                Some("icons/download.svg"),
                s.t("devices-copy"),
                Look::Plain,
                cx,
                move |t, _, _| {
                    let folder = t.default_folder();
                    t.send_device(DeviceCmd::Copy {
                        device: device.clone(),
                        job: job.clone(),
                        folder,
                    });
                },
            )
            .h(px(32.))
            .text_size(px(13.))
        });
        let fill = match copy.filter(|_| running) {
            Some(f) => Some(f.bytes_done as f32 / f.size.unwrap_or(0).max(1) as f32),
            None => r.fill,
        };
        div()
            .flex()
            .items_center()
            .gap(px(14.))
            .py(px(8.))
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
                    .child(self.help_text(r.detail.clone()).truncate())
                    .children(note.map(|(t, col)| self.help_text(t).text_color(col)))
                    .children(fill.map(|f| {
                        div().mt(px(5.)).child(self.bar(
                            &[Segment {
                                share: 1.0,
                                fill: f,
                                who: ndm_view::Who::Peer,
                            }],
                            5.,
                            0.,
                            false,
                        ))
                    })),
            )
            .children(
                (!r.percent.is_empty())
                    .then(|| figure(div().flex_none().text_color(c.peer)).child(r.percent.clone())),
            )
            .children(toggle)
            .children(get)
    }

    /// Something that is not as the person set it up.
    fn warning(&self, text: String) -> Div {
        let c = self.c;
        div()
            .mt(px(6.))
            .px(px(12.))
            .py(px(10.))
            .flex()
            .items_start()
            .gap(px(10.))
            .rounded(px(theme::RADIUS_SM))
            .bg(c.warn_soft)
            .child(
                div()
                    .pt(px(1.))
                    .child(icon("icons/circle-alert.svg", 16., c.warn)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(14.))
                    .text_color(c.warn)
                    .child(text),
            )
    }

    /// The Devices page, in place of the list and the details pane.
    pub(super) fn devices_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.c;
        let s = self.p.strings();
        let vm = self.devices_view();
        let add = |look: Look, cx: &mut Context<Self>| {
            self.icon_text_button(
                "device-add",
                Some("icons/plus.svg"),
                s.t("devices-add"),
                look,
                cx,
                |t, _, cx| t.start_pairing(cx),
            )
        };
        let mut col = div().max_w(px(720.)).flex().flex_col().gap(px(14.));
        if vm.removed {
            col = col.child(
                div()
                    .px(px(16.))
                    .py(px(12.))
                    .rounded(px(theme::RADIUS_SM))
                    .bg(c.warn_soft)
                    .text_size(px(14.))
                    .text_color(c.warn)
                    .child(s.t("devices-removed")),
            );
        }
        if vm.paired {
            let rows: Vec<_> = vm
                .devices
                .iter()
                .enumerate()
                .map(|(i, d)| self.device_row(i, d, vm.can_manage, cx))
                .collect();
            let tick = |id: &'static str, on: bool, name: &str, help: String, cmd: DeviceCmd| {
                div()
                    .id(id)
                    .mt(px(6.))
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |t, _, _, _| t.send_device(cmd.clone())))
                    .child(
                        div()
                            .pt(px(2.))
                            .child(self.checkbox((id, 0usize), on, s.t(name))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(14.)).child(s.t(name)))
                            .child(self.help_text(help)),
                    )
            };
            let own = &self.devices.settings;
            let accept = tick(
                "devices-accept",
                own.accept_jobs,
                "devices-accept",
                s.t("devices-accept-help"),
                DeviceCmd::Accept(!own.accept_jobs),
            );
            let help = tick(
                "devices-help",
                own.help,
                "devices-help",
                help_line(s),
                DeviceCmd::Help(!own.help),
            );
            let remote = remote_rows(&self.devices.jobs, s, &self.view_ctx());
            let downloads = if remote.is_empty() {
                vec![self.help_text(s.t("devices-downloads-none"))]
            } else {
                remote
                    .iter()
                    .take(100)
                    .enumerate()
                    .map(|(i, r)| self.remote_row_el(i, r, cx))
                    .collect()
            };
            col = col
                .child(
                    self.card()
                        .p(px(20.))
                        .gap(px(4.))
                        .children(rows)
                        .child(div().h(px(1.)).my(px(10.)).bg(c.line))
                        .child(accept)
                        .child(help)
                        .children(
                            own_help_notes(&self.devices.list, own, s)
                                .into_iter()
                                .map(|note| self.warning(note)),
                        ),
                )
                .child(
                    self.card()
                        .p(px(20.))
                        .gap(px(4.))
                        .child(self.section_title(s.t("devices-downloads")))
                        .children(downloads),
                );
        } else {
            col = col.child(
                self.card()
                    .p(px(28.))
                    .gap(px(8.))
                    .child(icon("icons/monitor-smartphone.svg", 40., c.accent))
                    .child(
                        div()
                            .mt(px(8.))
                            .text_size(px(20.))
                            .line_height(px(28.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(s.t("devices-intro-title")),
                    )
                    .child(
                        div()
                            .max_w(px(520.))
                            .text_size(px(14.))
                            .line_height(px(21.))
                            .text_color(c.ink_muted)
                            .child(s.t("devices-intro")),
                    )
                    .child(div().mt(px(12.)).flex().child(add(Look::Primary, cx))),
            );
            if let Some(code) = &self.devices.code {
                let empty = code.read(cx).value().trim().is_empty();
                let go = self
                    .button(
                        "device-join",
                        s.t("devices-join-go"),
                        false,
                        cx,
                        |t, w, cx| t.join_devices(w, cx),
                    )
                    .h(px(32.));
                col = col.child(
                    self.card()
                        .p(px(20.))
                        .gap(px(10.))
                        .child(self.section_title(s.t("devices-join")))
                        .child(self.help_text(s.t("devices-join-help")))
                        .child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(code).aria_label(s.t("devices-join"))),
                                )
                                .child(if empty { go.opacity(0.45) } else { go }),
                        ),
                );
            }
        }
        if !vm.devices.iter().any(|d| d.phone) {
            col = col.child(self.get_phone());
        }
        let header =
            (vm.paired && vm.can_manage).then(|| add(Look::Primary, cx).into_any_element());
        let body = div()
            .id("devices-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(theme::SPACE_6))
            .pb(px(32.))
            .children(
                self.banner_el()
                    .map(|b| div().pb(px(12.)).mx(px(-24.)).child(b)),
            )
            .child(col);
        self.page_shell("devices-title", s.t("devices-title"), header, body)
    }
}

fn device_icon(phone: bool) -> &'static str {
    if phone {
        "icons/smartphone.svg"
    } else {
        "icons/monitor.svg"
    }
}
