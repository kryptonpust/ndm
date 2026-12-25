//! The menu bar of macOS, and the keys people expect there. Compiled everywhere, so that a
//! mistake is found without a Mac; used on macOS only.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use gpui_kit::*;
use ndm_view::Strings;

use crate::app::AddDownload;

actions!(ndm_menu, [QuitApp, HideApp, CloseWindow, ShowWindow]);

pub fn install(strings: &Strings, cx: &mut App) {
    cx.on_action(|_: &QuitApp, cx| cx.quit());
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &ShowWindow, cx| crate::show_window(cx));
    cx.on_action(|_: &CloseWindow, cx| {
        // Later: the window that has the key pressed in it cannot be changed right now.
        cx.defer(|cx| {
            if let Some(w) = cx.active_window() {
                w.update(cx, |_, window, _| window.remove_window()).ok();
            }
        });
    });
    cx.bind_keys([
        KeyBinding::new("cmd-q", QuitApp, None),
        KeyBinding::new("cmd-h", HideApp, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
    ]);
    cx.set_menus([
        Menu::new("NDM").items([
            MenuItem::action(strings.t("tray-hide"), HideApp),
            MenuItem::separator(),
            MenuItem::action(strings.t("tray-quit-app"), QuitApp),
        ]),
        Menu::new(strings.t("menu-file")).items([
            MenuItem::action(strings.t("menu-add"), AddDownload),
            MenuItem::action(strings.t("menu-close"), CloseWindow),
        ]),
        Menu::new(strings.t("menu-window"))
            .items([MenuItem::action(strings.t("tray-show"), ShowWindow)]),
    ]);
}
