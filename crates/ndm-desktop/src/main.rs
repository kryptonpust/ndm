//! NDM desktop app.
//!
//! Flags (mostly for screenshots and tests): `--theme light|dark|system`,
//! `--open-add [URL]`, `--add-torrent FILE`, `--select N`, `--filter all|downloading|waiting|paused|failed|done`,
//! `--search TEXT`, `--automation` (start on the Automation page), `--menu N` / `--delete-file N` / `--trash N` (open the More menu, ask to delete the file permanently, or move to the trash on row N), `--background` (start hidden when there is a tray icon).
//! `NDM_HOME` moves the daemon's files (and this app's lock), `NDM_BIN` names the `ndm` executable.
//!
//! Links: every other argument is something to open (`magnet:?...`, `ndm:add?url=...`, an
//! `http(s)` link, a `.torrent` path). It opens the add dialog (in the running app when there
//! is one: a second launch hands its arguments over and exits). The registered handlers run
//! `ndm-desktop -- "<link>"`; after `--` nothing is a flag. See docs/ndm-scheme.md.

#![cfg_attr(test, allow(clippy::unwrap_used))]
// A released app opens no console window next to its own.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod app_settings;
mod bridge;
mod colors;
mod heal;
mod login;
mod mark;
mod menus;
mod notify;
mod single;
#[rustfmt::skip]
mod theme;
mod tray;
mod updates;

use std::borrow::Cow;

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::prelude::*;
use gpui_kit::*;
use ndm_view::Filter;

use app::{NdmApp, Options};

/// Options that take a value, so the value is not mistaken for a link.
const TAKES_VALUE: &[&str] = &[
    "--theme",
    "--open-add",
    "--select",
    "--add-torrent",
    "--menu",
    "--delete-file",
    "--trash",
    "--search",
    "--filter",
    "--page",
];

/// The running app's state, shared so a closed window can be reopened.
struct AppHandle(Entity<NdmApp>);
impl Global for AppHandle {}

/// Assets: our logo, falling back to the component library's icons.
struct Assets;
macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        &[
            ("ndm-mark.svg", include_bytes!("../assets/ndm-mark.svg")),
            $((
                concat!("icons/", $name, ".svg"),
                include_bytes!(concat!("../assets/icons/", $name, ".svg")),
            ),)*
        ]
    };
}

/// Ours, and those of Lucide (ISC, see assets/icons/LICENSE-LUCIDE).
const ICONS: &[(&str, &[u8])] = icons![
    "app-window",
    "archive",
    "arrow-down-to-line",
    "badge-check",
    "box",
    "calendar-clock",
    "circle-alert",
    "circle-check",
    "circle-pause",
    "clock",
    "copy",
    "disc-3",
    "download",
    "file",
    "file-text",
    "film",
    "folder",
    "folder-open",
    "hourglass",
    "image",
    "inbox",
    "layers",
    "link",
    "list-x",
    "monitor",
    "monitor-smartphone",
    "more",
    "mouse-pointer-click",
    "music",
    "pause",
    "play",
    "plus",
    "rotate-cw",
    "search",
    "settings",
    "smartphone",
    "trash",
    "watch",
    "x",
];

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ICONS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::Assets.load(path)
    }
    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

fn load_fonts(cx: &mut App) {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/Geist-Regular.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/Geist-Medium.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/Geist-SemiBold.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/GeistMono-Regular.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/GeistMono-Medium.ttf").as_slice()),
    ];
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        tracing::warn!("fonts: {e:#}");
    }
}

struct Args {
    theme: String,
    background: bool,
    opts: Options,
}

fn parse_args() -> Args {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut a = Args {
        theme: "system".into(),
        background: false,
        opts: Options::default(),
    };
    let mut i = 0;
    while i < argv.len() {
        let next = argv.get(i + 1).cloned();
        match argv[i].as_str() {
            "--theme" => {
                a.theme = next.unwrap_or_default();
                i += 1;
            }
            "--open-add" => {
                a.opts.open_add = Some(match next.filter(|n| !n.starts_with("--")) {
                    Some(n) => {
                        i += 1;
                        n
                    }
                    None => String::new(),
                });
            }
            "--select" => {
                a.opts.select = next.and_then(|n| n.parse().ok());
                i += 1;
            }
            "--add-torrent" => {
                a.opts.open_add.get_or_insert_with(String::new);
                a.opts.torrent_file = next;
                i += 1;
            }
            // Test flags: act on row N once the list has loaded (the real desktop gives us
            // no way to type, so screenshots and checks start in these states).
            "--menu" => {
                a.opts.select = next.as_deref().and_then(|n| n.parse().ok());
                a.opts.menu = a.opts.select;
                i += 1;
            }
            "--delete-file" => {
                a.opts.select = next.as_deref().and_then(|n| n.parse().ok());
                a.opts.delete_file = a.opts.select;
                i += 1;
            }
            "--trash" => {
                a.opts.select = next.as_deref().and_then(|n| n.parse().ok());
                a.opts.trash = a.opts.select;
                i += 1;
            }
            "--search" => {
                a.opts.search = next;
                i += 1;
            }
            "--filter" => {
                a.opts.filter = match next.as_deref() {
                    Some("downloading") => Some(Filter::Downloading),
                    Some("waiting") => Some(Filter::Waiting),
                    Some("paused") => Some(Filter::Paused),
                    Some("failed") => Some(Filter::Failed),
                    Some("done") => Some(Filter::Done),
                    _ => None,
                };
                i += 1;
            }
            "--automation" => a.opts.automation = true,
            "--page" => {
                a.opts.page = next;
                i += 1;
            }
            "--background" => a.background = true,
            // Everything after this is a link or a file, never an option.
            "--" => break,
            _ => {}
        }
        i += 1;
    }
    a
}

fn window_options(cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        // Matches assets/ndm-desktop.desktop so docks and the tray show the NDM icon and name.
        app_id: Some("ndm-desktop".into()),
        window_min_size: Some(size(px(960.), px(600.))),
        // The app draws its own title bar (see `NdmApp::title_bar`): transparent system
        // title bar with native traffic lights on macOS, client-side decorations elsewhere.
        titlebar: Some(TitlebarOptions {
            title: Some("NDM".into()),
            traffic_light_position: Some(point(px(14.), px(14.))),
            ..TitleBar::title_bar_options()
        }),
        app_owns_titlebar_drag: true,
        ..Default::default()
    }
}

/// Show the window: raise it, or open it again after it was closed to the tray.
pub fn show_window(cx: &mut App) {
    if let Some(w) = cx.windows().first().copied() {
        w.update(cx, |_, window, _| window.activate_window()).ok();
        cx.activate(true);
        return;
    }
    let Some(app) = cx.try_global::<AppHandle>().map(|h| h.0.clone()) else {
        return;
    };
    let opts = window_options(cx);
    let a2 = app.clone();
    open_window(opts, cx, move |_, _| a2).detach_and_log_err(cx);
    app.update(cx, |a, _| a.set_window_visible(true));
    cx.activate(true);
}

/// Tray "Show / Hide": closing the window keeps the app (and its tray icon) running.
pub fn toggle_window<T: 'static>(cx: &mut Context<T>) {
    let cx: &mut App = cx;
    if let Some(w) = cx.windows().first().copied() {
        w.update(cx, |_, window, _| window.remove_window()).ok();
    } else {
        show_window(cx);
    }
}

fn main() {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("ndm-desktop {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_env("NDM_LOG"))
        .with_writer(std::io::stderr)
        .init();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let cwd = std::env::current_dir().ok();
    let launch = ndm_link::Launch::from_args(&argv, TAKES_VALUE, cwd.as_deref());
    if launch.refused > 0 {
        tracing::warn!(
            "{} argument(s) are not links or .torrent files; ignored",
            launch.refused
        );
    }
    let guard = match single::acquire(&launch) {
        single::Instance::First(g) => g,
        single::Instance::Second => return,
    };
    // Old registrations are put right in the background.
    std::thread::spawn(heal::run);
    let mut args = parse_args();
    args.opts.links = launch.targets;
    let (show_tx, mut show_rx) = tokio::sync::mpsc::unbounded_channel::<single::Forward>();
    let open_tx = show_tx.clone();
    guard.serve(show_tx);
    let (msg_rx, cmd_tx) = bridge::spawn();
    let (tray_tx, mut tray_rx) = tokio::sync::mpsc::unbounded_channel::<tray::TrayCmd>();
    // The tray icon can be turned off in Settings (read at start-up).
    let saved = app_settings::AppSettings::load();
    args.background |= saved.start_hidden && saved.show_tray;

    // Without this GPUI ends the app with its last window, except on macOS: then there is no tray
    // to close to. `on_window_closed` below decides.
    let application = application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::Explicit);
    // macOS hands links and `.torrent` files to the running app as "open URLs" events.
    application.on_open_urls(move |urls| {
        let targets: Vec<_> = urls
            .iter()
            .filter_map(|u| ndm_link::parse_arg(u, None).ok())
            .collect();
        if !targets.is_empty() {
            let _ = open_tx.send(single::Forward::Open(targets));
        }
    });
    // macOS: a click on the Dock icon, also after the window was closed.
    application.on_reopen(show_window);
    application.run(move |cx: &mut App| {
        // One button in the taskbar with the entry in the Start menu, also when that is pinned.
        #[cfg(windows)]
        cx.set_app_identity(notify::BUNDLE_ID, "NDM");
        // Not before the app runs: on macOS the icon would create the application object itself,
        // of a kind that GPUI cannot use, and the app would end at once.
        let tray = saved
            .show_tray
            .then(|| tray::spawn(tray_tx, ndm_view::Strings::en_us()));
        let tray_active = tray.as_ref().map_or_else(
            || std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            |t| t.active.clone(),
        );
        gpui_kit::init(cx);
        app::bind_keys(cx);
        if cfg!(target_os = "macos") {
            menus::install(&ndm_view::Strings::en_us(), cx);
        }
        load_fonts(cx);
        let dark = match args.theme.as_str() {
            "dark" => true,
            "light" => false,
            _ => matches!(
                cx.window_appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        };
        Theme::change(
            if dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            None,
            cx,
        );
        colors::apply_to_components(
            &colors::Colors::new(if dark { &theme::DARK } else { &theme::LIGHT }, dark),
            cx,
        );

        // A closed window only ends the app when there is no tray icon to bring it back.
        let active = tray_active.clone();
        cx.on_window_closed(move |cx, _| {
            if cx.windows().is_empty() {
                if active.load(std::sync::atomic::Ordering::Relaxed) {
                    if let Some(h) = cx.try_global::<AppHandle>().map(|h| h.0.clone()) {
                        h.update(cx, |a, _| a.set_window_visible(false));
                    }
                } else {
                    cx.quit();
                }
            }
        })
        .detach();

        // Second launches and tray clicks.
        cx.spawn(async move |cx| {
            while let Some(f) = show_rx.recv().await {
                // macOS gives the link that started the app before the window is made.
                while !cx.update(|cx| cx.has_global::<AppHandle>()) {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(50))
                        .await;
                }
                cx.update(|cx| {
                    show_window(cx);
                    if let single::Forward::Open(targets) = f
                        && let Some(h) = cx.try_global::<AppHandle>().map(|h| h.0.clone())
                    {
                        h.update(cx, |a, cx| a.open_links(targets, cx));
                    }
                });
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Some(cmd) = tray_rx.recv().await {
                cx.update(|cx| {
                    if let Some(h) = cx.try_global::<AppHandle>().map(|h| h.0.clone()) {
                        h.update(cx, |a, cx| a.tray_command(cmd, cx));
                    }
                });
            }
        })
        .detach();

        let mut opts = args.opts.clone();
        opts.dark = dark;
        let mut parts = Some((msg_rx, cmd_tx, tray));
        let background = args.background;
        let tray_flag = tray_active.clone();
        let open = move |cx: &mut App| {
            let Some((rx, tx, tray)) = parts.take() else {
                return;
            };
            open_window(window_options(cx), cx, move |window, cx| {
                let app = cx.new(|cx| NdmApp::new(opts, rx, tx, tray, window, cx));
                cx.set_global(AppHandle(app.clone()));
                app
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        };
        if background {
            // Start hidden in the tray, but never invisibly: no tray icon means show the window.
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1500))
                    .await;
                let _ = tray_flag;
                cx.update(open);
            })
            .detach();
        } else {
            open(cx);
        }
    });
}
