//! Settings and History view-models: behaviour and snapshots.
#![allow(clippy::unwrap_used, missing_docs)]

use ndm_view::*;

const NOW: i64 = 1_797_592_080_000 + 3_600_000; // 2026-12-18 12:08 UTC
const DAY: i64 = 86_400_000;

fn job(key: &str, url: &str, state: StateInput, at: i64) -> JobInput {
    JobInput {
        key: key.into(),
        state,
        url: url.into(),
        dest_dir: "/home/me/Downloads".into(),
        filename: String::new(),
        size: None,
        bytes_done: 0,
        speed_bps: 0,
        parts: vec![],
        expect: None,
        receipt: None,
        created_at_ms: at,
        updated_at_ms: at,
        torrent: None,
        play_early: false,
        no_parts: false,
        in_pieces: false,
        together: None,
        helpers: Some(ndm_view::Helpers::ThisDevice),
    }
}

fn done(key: &str, name: &str, at: i64) -> JobInput {
    JobInput {
        filename: name.into(),
        size: Some(754_000_000),
        receipt: Some(ReceiptInput {
            path: format!("/home/me/Downloads/{name}"),
            files: Vec::new(),
            size: 754_000_000,
            sha256: "00".into(),
            blake3: "00".into(),
            verified: None,
            from_cache: false,
            finished_at_ms: at,
            publisher: None,
        }),
        ..job(
            key,
            &format!("https://example.org/{name}"),
            StateInput::Done,
            at,
        )
    }
}

fn ctx() -> ViewCtx {
    ViewCtx {
        now_ms: NOW,
        utc_offset_min: 0,
        home: Some("/home/me".into()),
        other_devices: false,
    }
}

fn presenter() -> Presenter {
    let mut p = Presenter::new();
    p.apply(vec![Input::Snapshot {
        epoch: "e".into(),
        seq: 1,
        jobs: vec![
            done("a", "debian.iso", NOW - 3_600_000),
            done("b", "older.iso", NOW - DAY - 1000),
            done("c", "ancient.iso", NOW - 9 * DAY),
            job(
                "d",
                "https://example.org/broken.bin",
                StateInput::Failed {
                    class: FailClass::Permanent,
                    message: "404".into(),
                },
                NOW - 2 * 3_600_000,
            ),
            job(
                "e",
                "https://example.org/stopped.bin",
                StateInput::Cancelled,
                NOW - 5000,
            ),
            job(
                "f",
                "https://example.org/running.bin",
                StateInput::Transferring,
                NOW,
            ),
            job(
                "g",
                "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a",
                StateInput::Cancelled,
                NOW - 4 * 3_600_000,
            ),
        ],
    }]);
    p
}

fn render_history(vm: &HistoryVm) -> String {
    let mut out = format!(
        "{} | {}\n",
        vm.title,
        vm.chips
            .iter()
            .map(|(_, l, sel)| if *sel { format!("[{l}]") } else { l.clone() })
            .collect::<Vec<_>>()
            .join(" ")
    );
    for g in &vm.groups {
        out += &format!("## {}\n", g.title);
        for r in &g.rows {
            out += &format!(
                "- {} | {} | {} | {:?}\n",
                r.name,
                r.detail,
                r.outcome_text,
                r.actions.iter().map(|a| a.label_id()).collect::<Vec<_>>()
            );
        }
    }
    if let Some(e) = &vm.empty {
        out += &format!("({e})\n");
    }
    out += &format!("{} shown of {}; {}\n", vm.shown, vm.total, vm.clear_label);
    out
}

#[test]
fn history_groups_by_day_newest_first_and_leaves_running_jobs_out() {
    let p = presenter();
    let vm = p.history(HistoryFilter::All, "", &ctx());
    assert_eq!(vm.total, 6);
    assert_eq!(vm.groups[0].title, "Today");
    assert_eq!(vm.groups[1].title, "Yesterday");
    assert_eq!(vm.groups[2].title, "9 Dec");
    assert!(vm.groups.iter().flat_map(|g| &g.rows).all(|r| r.key != "f"));
    insta::assert_snapshot!(render_history(&vm));
}

#[test]
fn history_filters_and_search() {
    let p = presenter();
    let failed = p.history(HistoryFilter::Failed, "", &ctx());
    assert_eq!(failed.shown, 1);
    assert_eq!(failed.groups[0].rows[0].key, "d");
    let q = p.history(HistoryFilter::All, "older", &ctx());
    assert_eq!(q.shown, 1);
    let none = p.history(HistoryFilter::Done, "stopped", &ctx());
    assert_eq!(none.empty.as_deref(), Some("Nothing matches."));
    assert_eq!(
        none.total, 6,
        "clear history counts all entries, not the filtered ones"
    );
    assert_eq!(
        Presenter::new()
            .history(HistoryFilter::All, "", &ctx())
            .total,
        0
    );
}

#[test]
fn history_actions_depend_on_the_outcome() {
    let p = presenter();
    let vm = p.history(HistoryFilter::All, "", &ctx());
    let row = |k: &str| {
        vm.groups
            .iter()
            .flat_map(|g| &g.rows)
            .find(|r| r.key == k)
            .unwrap()
    };
    assert!(row("a").actions.contains(&HistoryAction::Open));
    assert!(row("a").actions.contains(&HistoryAction::CheckAgain));
    assert!(!row("d").actions.contains(&HistoryAction::Open));
    assert!(row("d").actions.contains(&HistoryAction::DownloadAgain));
    assert!(row("g").actions.contains(&HistoryAction::CopyLink));
    assert_eq!(Strings::en_us().t("history-action-check"), "Check again");
}

fn settings() -> SettingsInput {
    SettingsInput {
        download_dir: None,
        system_download_dir: "/home/me/Downloads".into(),
        max_jobs: 4,
        connections: 8,
        speed_bps: Some(2_500_000),
        seed_ratio_percent: Some(150),
        seed_minutes: None,
        upload_bps: None,
        start_at_login: false,
        show_tray: true,
        start_hidden: false,
        ask_before_adding: true,
        links: LinksInput {
            supported: true,
            ours: false,
            current: Some("firefox.desktop".into()),
        },
        check_site_manifest: true,
        check_checksum_files: false,
        compute_hashes: false,
        update_yt_dlp: Some(true),
        updates: Some(UpdatesInput {
            auto: true,
            channel: "stable".into(),
            state: UpdateState::UpToDate,
        }),
        browsers: vec![
            browser("chrome", "Chrome", BrowserState::Connected),
            browser("firefox", "Firefox", BrowserState::Helper),
            BrowserInput {
                detected: false,
                ..browser("edge", "Edge", BrowserState::None)
            },
        ],
        version: "0.0.1".into(),
        data_dir: "/home/me/.local/share/ndm".into(),
    }
}

#[test]
fn settings_view_model() {
    let s = Strings::en_us();
    let vm = settings().view(&s);
    assert_eq!(vm.speed_text, "2.5");
    assert_eq!(vm.seed_mode, SeedMode::Ratio);
    assert_eq!(vm.seed_value_text, "1.5");
    assert!(vm.links_button_enabled);
    assert_eq!(
        vm.links_status,
        "Magnet links open with firefox.desktop now."
    );
    let checks: Vec<_> = vm
        .checks
        .iter()
        .map(|t| (t.label.as_str(), t.on, t.help.as_deref().unwrap_or("")))
        .collect();
    assert_eq!(
        checks,
        [
            (
                "Check site signatures",
                true,
                "After a download, read the site's signed file list, if it has one. NDM remembers the site's key the first time."
            ),
            (
                "Check published checksum files",
                false,
                "Look for SHA256SUMS and similar files next to the download."
            ),
            (
                "Compute checksums for every download",
                false,
                "Works out the SHA-256 and BLAKE3 of each file, and lets NDM reuse files you already have. Large downloads take longer to finish."
            ),
            (
                "Get yt-dlp for YouTube and keep it up to date",
                true,
                "YouTube videos need it. NDM gets it from the yt-dlp project on GitHub when you first add one, then looks for a new version about once a day. It uses only versions the project has signed."
            ),
        ]
    );
    assert!(vm.updates.set_up && vm.updates.check_enabled);
    assert_eq!(vm.updates.status, "You're up to date.");
    let mut off = settings();
    off.show_tray = false;
    assert!(
        !off.view(&s).general[2].enabled,
        "start hidden needs the tray"
    );
    insta::assert_debug_snapshot!(vm);
}

#[test]
fn updates_section_follows_the_updater() {
    let s = Strings::en_us();
    // No update key: the old sentence, no controls.
    let mut none = settings();
    none.updates = None;
    let u = none.view(&s).updates;
    assert_eq!(u.status, "Updates aren't set up in this build of NDM.");
    assert!(!u.set_up && u.auto.is_none() && u.channels.is_empty() && u.action.is_none());

    let with = |state, channel: &str| {
        let mut i = settings();
        i.updates = Some(UpdatesInput {
            auto: false,
            channel: channel.into(),
            state,
        });
        i.view(&s).updates
    };
    let u = with(UpdateState::Idle, "beta");
    assert!(!u.auto.as_ref().unwrap().on);
    let ch: Vec<_> = u.channels.iter().map(|c| (c.id, c.selected)).collect();
    assert_eq!(ch, [("stable", false), ("beta", true)]);
    assert_eq!(u.check_label, "Check now");
    assert!(u.action.is_none());

    let u = with(UpdateState::Checking, "stable");
    assert!(!u.check_enabled);
    let u = with(
        UpdateState::Ready {
            version: "0.2.0".into(),
        },
        "stable",
    );
    assert_eq!(u.status, "NDM 0.2.0 is ready. Restart to update.");
    assert_eq!(
        u.action,
        Some((UpdateAction::Restart, "Restart to update".to_owned()))
    );
    let u = with(
        UpdateState::Available {
            version: "0.2.0".into(),
            how: UpdateHow::Manual,
        },
        "stable",
    );
    assert!(
        u.action.is_none(),
        "the What's new button is not a settings action"
    );
}

#[test]
fn settings_parsers_say_what_is_wrong() {
    let s = Strings::en_us();
    assert_eq!(parse_max_jobs("8", &s), Ok(8));
    assert!(parse_max_jobs("0", &s).is_err() && parse_max_jobs("65", &s).is_err());
    assert_eq!(parse_connections(" 16 ", &s), Ok(16));
    assert!(parse_connections("x", &s).is_err());
    assert_eq!(parse_speed_mb("", 1, &s), Ok(None));
    assert_eq!(parse_speed_mb("1,5", 1, &s), Ok(Some(1_500_000)));
    assert!(parse_speed_mb("-2", 1, &s).is_err());
    assert!(
        parse_speed_mb("0.001", 16_384, &s)
            .unwrap_err()
            .contains("smallest")
    );
    assert_eq!(parse_ratio_percent("1.5", &s), Ok(150));
    assert!(parse_ratio_percent("0", &s).is_err());
    assert_eq!(parse_minutes("90", &s), Ok(90));
    assert!(parse_minutes("0", &s).is_err());
}

fn browser(key: &str, name: &str, state: BrowserState) -> BrowserInput {
    BrowserInput {
        key: key.into(),
        name: name.into(),
        detected: true,
        state,
        can_add: key != "firefox",
        one_click: false,
        update: false,
        folder: "/home/me/NDM browser extension".into(),
        page: "chrome://extensions".into(),
        system: System::Linux,
    }
}

#[test]
fn a_browser_row_says_what_to_do_next() {
    let s = Strings::en_us();
    let row = |b: BrowserInput| {
        let vm = SettingsInput {
            browsers: vec![b],
            ..settings()
        }
        .view(&s);
        vm.browsers.into_iter().next().expect("a row")
    };
    let new = row(BrowserInput {
        one_click: true,
        ..browser("chrome", "Chrome", BrowserState::None)
    });
    assert_eq!(new.button.as_deref(), Some("Add to Chrome"));
    assert!(new.status.contains("password") && !new.added && new.steps.is_none());
    let firefox = row(browser("firefox", "Firefox", BrowserState::None));
    assert!(firefox.button.is_none() && firefox.status.contains("Mozilla"));
    let restart = row(BrowserInput {
        one_click: true,
        update: true,
        ..browser("chrome", "Chrome", BrowserState::Restart)
    });
    assert!(restart.status.contains("close Chrome completely"));
    assert_eq!(
        (restart.button.as_deref(), restart.added),
        (Some("Remove"), true)
    );
    assert_eq!(restart.update.as_deref(), Some("Update"));
    let steps = row(browser("brave", "Brave", BrowserState::Steps));
    let steps = steps.steps.expect("steps");
    assert_eq!(steps.lines.len(), 3);
    assert!(steps.lines[0].contains("Brave"));
    let mac = row(BrowserInput {
        system: System::Mac,
        ..browser("chrome", "Chrome", BrowserState::Steps)
    });
    assert!(mac.steps.expect("steps").lines[2].contains("Command"));
}
