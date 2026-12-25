//! Tray icon. Linux: `ksni` (StatusNotifierItem over D-Bus, no GTK). macOS and
//! Windows: `tray-icon` (written from its docs, not compiled or run here).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::mpsc::UnboundedSender;

/// What a tray click asks the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCmd {
    /// Show or hide the window.
    ToggleWindow,
    /// Pause all, or resume all when `resume` is set in the tray state.
    BulkPauseResume,
    /// Switch start-at-login.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only the Linux tray has it
    ToggleLogin,
    /// Quit the app; downloads go on in the daemon.
    QuitApp,
    /// Quit the app and stop the daemon.
    QuitAll,
}

/// What the tray menu shows; the app updates it when things change.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrayState {
    /// The window is on screen.
    pub window_visible: bool,
    /// The bulk item reads "Resume all" (else "Pause all").
    pub resume: bool,
    /// Nothing to pause or resume.
    pub bulk_disabled: bool,
    /// Start at login is on.
    pub login: bool,
    /// Hover text.
    pub tooltip: String,
}

/// Colour of the tray mark: light on a dark panel (GNOME's top bar is dark in both
/// themes), ink on a light one. `NDM_TRAY_ICON=dark|light` picks the mark colour for
/// panels that follow the theme (KDE); Status Notifier gives us no way to ask.
fn tray_mark_rgb() -> [u8; 3] {
    match std::env::var("NDM_TRAY_ICON").as_deref() {
        Ok("dark") => crate::mark::INK,
        _ => crate::mark::LIGHT,
    }
}

/// Keeps the tray alive and lets the app update it.
#[derive(Clone)]
pub struct TrayHandle {
    updates: std::sync::mpsc::Sender<TrayState>,
    /// True once a tray host accepted the icon (Linux: a StatusNotifierWatcher exists).
    pub active: Arc<AtomicBool>,
}

impl TrayHandle {
    /// Push a new state to the menu.
    pub fn update(&self, s: TrayState) {
        let _ = self.updates.send(s);
    }
}

#[cfg(target_os = "linux")]
pub fn spawn(tx: UnboundedSender<TrayCmd>, strings: ndm_view::Strings) -> TrayHandle {
    use ksni::menu::{CheckmarkItem, StandardItem};
    use ksni::{MenuItem, TrayMethods};

    struct Tray {
        tx: UnboundedSender<TrayCmd>,
        s: ndm_view::Strings,
        st: TrayState,
    }

    impl ksni::Tray for Tray {
        fn id(&self) -> String {
            "ndm-desktop".into()
        }
        fn title(&self) -> String {
            "NDM".into()
        }
        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip {
                title: self.st.tooltip.clone(),
                ..Default::default()
            }
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            // Every size the small mark is drawn for; the host picks the one that fits its panel.
            let fg = tray_mark_rgb();
            crate::mark::SIZES
                .iter()
                .map(|&size| {
                    let mut data = Vec::with_capacity(size * size * 4);
                    for [r, g, b, a] in crate::mark::rgba(size, fg) {
                        data.extend_from_slice(&[a, r, g, b]); // ARGB32
                    }
                    ksni::Icon {
                        width: size as i32,
                        height: size as i32,
                        data,
                    }
                })
                .collect()
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            let _ = self.tx.send(TrayCmd::ToggleWindow);
        }
        fn menu(&self) -> Vec<MenuItem<Self>> {
            let item = |label: String, cmd: TrayCmd, enabled: bool| {
                StandardItem {
                    label,
                    enabled,
                    activate: Box::new(move |t: &mut Self| {
                        let _ = t.tx.send(cmd);
                    }),
                    ..Default::default()
                }
                .into()
            };
            vec![
                item(
                    self.s.t(if self.st.window_visible {
                        "tray-hide"
                    } else {
                        "tray-show"
                    }),
                    TrayCmd::ToggleWindow,
                    true,
                ),
                item(
                    self.s.t(if self.st.resume {
                        "tray-resume-all"
                    } else {
                        "tray-pause-all"
                    }),
                    TrayCmd::BulkPauseResume,
                    !self.st.bulk_disabled,
                ),
                CheckmarkItem {
                    label: self.s.t("settings-start-at-login"),
                    checked: self.st.login,
                    activate: Box::new(|t: &mut Self| {
                        let _ = t.tx.send(TrayCmd::ToggleLogin);
                    }),
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                item(self.s.t("tray-quit-app"), TrayCmd::QuitApp, true),
                item(self.s.t("tray-quit-all"), TrayCmd::QuitAll, true),
            ]
        }
    }

    let (utx, urx) = std::sync::mpsc::channel::<TrayState>();
    let active = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&active);
    std::thread::Builder::new()
        .name("ndm-tray".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                // Without assume_sni_available a missing StatusNotifierWatcher is an error, which is
                // how we know there is no tray to hide to.
                let tray = Tray {
                    tx,
                    s: strings,
                    st: TrayState::default(),
                };
                match tray.spawn().await {
                    Ok(handle) => {
                        flag.store(true, Ordering::Relaxed);
                        loop {
                            // Poll the std channel; updates are rare.
                            while let Ok(st) = urx.try_recv() {
                                handle.update(move |t| t.st = st).await;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        }
                    }
                    Err(e) => tracing::info!("no tray icon: {e}"),
                }
            });
        })
        .ok();
    TrayHandle {
        updates: utx,
        active,
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[allow(clippy::needless_pass_by_value)] // the same shape as on Linux, which keeps the strings
pub fn spawn(tx: UnboundedSender<TrayCmd>, strings: ndm_view::Strings) -> TrayHandle {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{Icon, TrayIconBuilder};

    let (utx, _urx) = std::sync::mpsc::channel::<TrayState>();
    let active = Arc::new(AtomicBool::new(false));
    // UNTESTED: must run on the main thread after GPUI's event loop exists; menu texts are static here.
    let menu = Menu::new();
    let show = MenuItem::new(strings.t("tray-show"), true, None);
    let bulk = MenuItem::new(strings.t("tray-pause-all"), true, None);
    let quit = MenuItem::new(strings.t("tray-quit-app"), true, None);
    let quit_all = MenuItem::new(strings.t("tray-quit-all"), true, None);
    let _ = menu.append_items(&[&show, &bulk, &quit, &quit_all]);
    // macOS draws the icon as a template (alpha only, the menu bar tints it): use the ink mark.
    let fg = if cfg!(target_os = "macos") {
        crate::mark::INK
    } else {
        tray_mark_rgb()
    };
    let rgba: Vec<u8> = crate::mark::rgba(32, fg).into_iter().flatten().collect();
    let builder = TrayIconBuilder::new().with_menu(Box::new(menu));
    if let Ok(icon) = Icon::from_rgba(rgba, 32, 32) {
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(icon);
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_icon(icon);
        if let Ok(t) = builder.with_tooltip("NDM").build() {
            std::mem::forget(t);
            active.store(true, Ordering::Relaxed);
        }
    }
    let ids = (
        show.id().clone(),
        bulk.id().clone(),
        quit.id().clone(),
        quit_all.id().clone(),
    );
    std::thread::spawn(move || {
        while let Ok(ev) = MenuEvent::receiver().recv() {
            let cmd = if ev.id == ids.0 {
                TrayCmd::ToggleWindow
            } else if ev.id == ids.1 {
                TrayCmd::BulkPauseResume
            } else if ev.id == ids.2 {
                TrayCmd::QuitApp
            } else if ev.id == ids.3 {
                TrayCmd::QuitAll
            } else {
                continue;
            };
            let _ = tx.send(cmd);
        }
    });
    TrayHandle {
        updates: utx,
        active,
    }
}
