//! Behaviour of the list model and presenter, and snapshots of the view-models.
#![allow(clippy::unwrap_used, missing_docs)]

use ndm_view::*;

const NOW: i64 = 1_797_592_080_000 + 3_600_000; // 2026-12-18 12:08 UTC
const MIN: i64 = 60_000;

fn ctx() -> ViewCtx {
    ViewCtx {
        now_ms: NOW,
        utc_offset_min: 0,
        home: Some("/home/me".into()),
        other_devices: false,
    }
}

fn job(key: &str, url: &str, state: StateInput, created: i64) -> JobInput {
    JobInput {
        key: key.into(),
        state,
        url: url.into(),
        dest_dir: "/home/me/models".into(),
        filename: String::new(),
        size: None,
        bytes_done: 0,
        speed_bps: 0,
        parts: vec![],
        expect: None,
        receipt: None,
        created_at_ms: created,
        updated_at_ms: created,
        torrent: None,
        play_early: false,
        no_parts: false,
        in_pieces: false,
        together: None,
        helpers: Some(ndm_view::Helpers::ThisDevice),
    }
}

fn part(start: u64, end: u64, done: u64) -> PartInput {
    PartInput {
        start,
        end,
        done,
        active: done < end - start,
        peer: false,
    }
}

/// Eight equal parts of a 42.5 GB file, 18.4 GB written, 61 MB/s.
fn llama() -> JobInput {
    let total = 42_500_000_000u64;
    let each = total / 8;
    let done = [1.0, 1.0, 0.64, 0.38, 0.58, 0.3, 0.22, 0.1];
    let parts: Vec<PartInput> = (0..8)
        .map(|i| {
            part(
                i as u64 * each,
                (i as u64 + 1) * each,
                (each as f64 * done[i]) as u64,
            )
        })
        .collect();
    JobInput {
        filename: "Llama-3.1-70B-Instruct-Q4_K_M.gguf".into(),
        size: Some(total),
        bytes_done: parts.iter().map(|p| p.done).sum(),
        speed_bps: 61_000_000,
        parts,
        expect: Some("sha256".into()),
        ..job(
            "llama",
            "https://huggingface.co/meta-llama/Llama-3.1-70B-Instruct-GGUF/resolve/main/Llama-3.1-70B-Instruct-Q4_K_M.gguf?download=true",
            StateInput::Transferring,
            100,
        )
    }
}

fn done_job() -> JobInput {
    JobInput {
        filename: "debian-13.2.0-amd64-netinst.iso".into(),
        size: Some(754_000_000),
        bytes_done: 754_000_000,
        receipt: Some(ReceiptInput {
            path: "/home/me/Downloads/debian-13.2.0-amd64-netinst.iso".into(),
            files: Vec::new(),
            size: 754_000_000,
            sha256: "9f2c41aa00112233445566778899aabbccddeeff00112233445566777be41a".into(),
            blake3: "b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3".into(),
            verified: Some(true),
            from_cache: false,
            finished_at_ms: NOW - MIN * 60, // 11:08 today
            publisher: None,
        }),
        expect: Some("sha256".into()),
        ..job(
            "debian",
            "https://cdimage.debian.org/debian-cd/current/debian-13.2.0-amd64-netinst.iso",
            StateInput::Done,
            50,
        )
    }
}

fn snapshot(jobs: Vec<JobInput>) -> Input {
    Input::Snapshot {
        epoch: "e1".into(),
        seq: 10,
        jobs,
    }
}

fn ev(seq: u64, change: Change) -> Input {
    Input::Event {
        epoch: "e1".into(),
        seq,
        change,
    }
}

fn render_row(vm: &RowVm) -> String {
    let runs: Vec<String> = vm
        .secondary
        .iter()
        .map(|r| format!("{:?}({})", r.tone, r.text))
        .collect();
    let segs: Vec<String> = vm
        .segments
        .iter()
        .map(|s| format!("{:.2}/{:.2}/{:?}", s.share, s.fill, s.who))
        .collect();
    format!(
        "name: {}\nsecondary: {}\nfigure: {:?}  speed: {:?}\nbar: {} [{}]\ntoggle: {:?}  menu: {:?}  fix: {:?}\nlabel: {}\n",
        vm.name,
        runs.join(" "),
        vm.figure,
        vm.speed,
        vm.show_bar,
        segs.join(" "),
        vm.toggle,
        vm.menu,
        vm.fix,
        vm.label,
    )
}

fn render_details(d: &DetailsVm) -> String {
    let mut out = format!(
        "title: {}\nsubtitle: {}\nbig: {:?}\nstate: {:?}\nsummary: {:?}\n",
        d.title,
        d.subtitle,
        d.big,
        d.state.iter().map(|r| &r.text).collect::<Vec<_>>(),
        d.parts_summary
    );
    out += &format!("segments: {}\n", d.segments.len());
    for p in &d.parts {
        out += &format!(
            "part: {} | {} | {:.2} | {:?}\n",
            p.label, p.percent, p.fill, p.who
        );
    }
    let map: String = d
        .pieces
        .iter()
        .map(|p| match p {
            Piece::Finished => '#',
            Piece::InFlight => '~',
            Piece::Peer => 'p',
            Piece::Empty => '.',
        })
        .collect();
    out += &format!("pieces: {map}\npieces_label: {:?}\n", d.pieces_label);
    for f in &d.facts {
        out += &format!("fact: {}: {} (mono={})\n", f.label, f.value, f.mono);
    }
    for h in &d.hashes {
        out += &format!("hash: {}: {} ({} chars)\n", h.label, h.short, h.full.len());
    }
    if !d.publisher.is_empty() {
        let runs: Vec<String> = d
            .publisher
            .iter()
            .map(|r| format!("{:?}({})", r.tone, r.text))
            .collect();
        out += &format!("publisher: {}\n", runs.join(" "));
    }
    if !d.check_actions.is_empty() {
        let labels: Vec<String> = d
            .check_actions
            .iter()
            .map(|a| format!("{a:?} -> {}", Strings::en_us().t(a.label_id())))
            .collect();
        out += &format!("check actions: {}\n", labels.join(", "));
    }
    if !d.files.is_empty() {
        out += &format!(
            "files: {} (button: {:?}, more: {:?})\n",
            d.files_summary, d.files_button, d.files_more
        );
        for f in &d.files {
            out += &format!(
                "file: [{}] #{} {} | {} | {:?} | {:.2}\n",
                if f.first { '1' } else { ' ' },
                f.index,
                f.name,
                f.size,
                f.percent,
                f.fill
            );
        }
    }
    out += &format!(
        "actions: {:?}  menu: {:?}\nfolder: {}\n",
        d.actions, d.menu, d.folder
    );
    out
}

fn presenter_with(jobs: Vec<JobInput>) -> Presenter {
    let mut p = Presenter::new();
    p.apply([Input::Connected, snapshot(jobs)]);
    p
}

fn row_of(j: JobInput) -> String {
    let p = presenter_with(vec![j]);
    render_row(&p.row(0, &ctx()).unwrap())
}

// ---------------------------------------------------------------- snapshots

#[test]
fn row_downloading_with_eight_parts() {
    insta::assert_snapshot!(row_of(llama()));
}

#[test]
fn row_states_in_words() {
    let mut out = String::new();
    let cases: Vec<(&str, JobInput)> = vec![
        (
            "queued",
            job(
                "q",
                "https://example.com/files/new-thing.zip",
                StateInput::Queued,
                1,
            ),
        ),
        (
            "resolving",
            job(
                "r",
                "https://example.com/files/new-thing.zip",
                StateInput::Resolving,
                1,
            ),
        ),
        (
            "resolving, bare host",
            job("r2", "https://example.com/", StateInput::Resolving, 1),
        ),
        (
            "starting",
            JobInput {
                size: Some(1_000_000_000),
                ..job("s", "https://h.org/a.bin", StateInput::Transferring, 1)
            },
        ),
        (
            "running, but nothing comes in",
            JobInput {
                size: Some(1_000_000_000),
                bytes_done: 80_000_000,
                ..job("n", "https://h.org/a.bin", StateInput::Transferring, 1)
            },
        ),
        (
            "verifying",
            JobInput {
                size: Some(5_000_000),
                bytes_done: 5_000_000,
                ..job("v", "https://h.org/a.bin", StateInput::Verifying, 1)
            },
        ),
        (
            "saving",
            JobInput {
                size: Some(5_000_000),
                bytes_done: 5_000_000,
                ..job("m", "https://h.org/a.bin", StateInput::Materialising, 1)
            },
        ),
        (
            "paused",
            JobInput {
                size: Some(6_100_000_000),
                bytes_done: 700_000_000,
                parts: vec![part(0, 100, 30), part(100, 200, 12)],
                ..job(
                    "p",
                    "https://releases.ubuntu.com/26.04/ubuntu-26.04-desktop-amd64.iso",
                    StateInput::Paused,
                    1,
                )
            },
        ),
        (
            "cancelled",
            job("c", "https://h.org/a.bin", StateInput::Cancelled, 1),
        ),
        (
            "waiting for disk",
            JobInput {
                size: Some(100),
                bytes_done: 10,
                ..job(
                    "w",
                    "https://h.org/a.bin",
                    StateInput::Waiting("disk_space".into()),
                    1,
                )
            },
        ),
        (
            "waiting other",
            job(
                "w2",
                "https://h.org/a.bin",
                StateInput::Waiting("wifi".into()),
                1,
            ),
        ),
        (
            "waiting: the same torrent runs in another job",
            job(
                "w3",
                MAGNET,
                StateInput::Waiting(ndm_view::input::WAIT_TORRENT_ACTIVE.into()),
                1,
            ),
        ),
        (
            "failed: link expired",
            JobInput {
                filename: "studio-recording-final.wav".into(),
                ..job(
                    "f1",
                    "https://h.org/a.wav",
                    StateInput::Failed {
                        class: FailClass::NeedsInput,
                        message: "403".into(),
                    },
                    1,
                )
            },
        ),
        (
            "failed: local",
            job(
                "f2",
                "https://h.org/a.bin",
                StateInput::Failed {
                    class: FailClass::Local,
                    message: "No space left on device.".into(),
                },
                1,
            ),
        ),
        ("done, verified", done_job()),
        (
            "done, from cache",
            JobInput {
                filename: "blender-4.5-linux-x64.tar.xz".into(),
                receipt: Some(ReceiptInput {
                    size: 382_000_000,
                    from_cache: true,
                    ..done_job().receipt.unwrap()
                }),
                ..done_job()
            },
        ),
        (
            "done, nothing to compare",
            JobInput {
                receipt: Some(ReceiptInput {
                    verified: None,
                    finished_at_ms: NOW - 30 * 3_600_000,
                    publisher: None,
                    ..done_job().receipt.unwrap()
                }),
                ..done_job()
            },
        ),
        (
            "done, long ago",
            JobInput {
                receipt: Some(ReceiptInput {
                    verified: None,
                    finished_at_ms: NOW - 90 * 86_400_000,
                    publisher: None,
                    ..done_job().receipt.unwrap()
                }),
                ..done_job()
            },
        ),
    ];
    for (title, j) in cases {
        out += &format!("--- {title}\n{}\n", row_of(j));
    }
    insta::assert_snapshot!(out);
}

#[test]
fn details_while_downloading() {
    let mut p = presenter_with(vec![llama()]);
    p.select(p.id_at(0));
    insta::assert_snapshot!(render_details(&p.details(&ctx()).unwrap()));
}

#[test]
fn details_when_done_show_the_receipt() {
    let mut p = presenter_with(vec![done_job()]);
    p.select(p.id_at(0));
    insta::assert_snapshot!(render_details(&p.details(&ctx()).unwrap()));
}

fn done_with_publisher(p: Option<PublisherInput>) -> JobInput {
    let mut j = done_job();
    if let Some(r) = j.receipt.as_mut() {
        r.verified = None;
        r.publisher = p;
    }
    j.expect = None;
    j
}

fn publisher_cases() -> Vec<(&'static str, Option<PublisherInput>)> {
    vec![
        ("not checked", None),
        (
            "signed by the site",
            Some(PublisherInput::SiteSigned {
                domain: "example.org".into(),
            }),
        ),
        (
            "matches a published sha-256",
            Some(PublisherInput::ChecksumMatch {
                domain: "example.org".into(),
                algo: "sha256".into(),
            }),
        ),
        (
            "matches a published sha-512",
            Some(PublisherInput::ChecksumMatch {
                domain: "example.org".into(),
                algo: "sha512".into(),
            }),
        ),
        (
            "mismatch",
            Some(PublisherInput::Mismatch {
                domain: "example.org".into(),
            }),
        ),
        (
            "key changed",
            Some(PublisherInput::KeyChanged {
                domain: "example.org".into(),
                new_key_id: "k1-0123456789abcdef".into(),
            }),
        ),
        (
            "check failed",
            Some(PublisherInput::CheckFailed {
                domain: "example.org".into(),
                reason: "its manifest was rejected: it expired".into(),
            }),
        ),
        ("checked, nothing found", Some(PublisherInput::Nothing)),
    ]
}

#[test]
fn details_say_what_the_file_checks_found() {
    let mut out = String::new();
    for (name, p) in publisher_cases() {
        let mut pr = presenter_with(vec![done_with_publisher(p)]);
        pr.select(pr.id_at(0));
        out += &format!(
            "== {name}\n{}\n",
            render_details(&pr.details(&ctx()).unwrap())
        );
    }
    insta::assert_snapshot!(out);
}

#[test]
fn rows_show_the_check_mark_or_the_mismatch() {
    let mut out = String::new();
    for (name, p) in publisher_cases() {
        let pr = presenter_with(vec![done_with_publisher(p)]);
        out += &format!("== {name}\n{}\n", render_row(&pr.row(0, &ctx()).unwrap()));
    }
    insta::assert_snapshot!(out);
}

#[test]
fn a_digest_the_person_gave_still_says_verified_in_the_row() {
    let mut j = done_with_publisher(Some(PublisherInput::SiteSigned {
        domain: "example.org".into(),
    }));
    j.receipt.as_mut().unwrap().verified = Some(true);
    j.expect = Some("sha256:00".into());
    let pr = presenter_with(vec![j]);
    let row = render_row(&pr.row(0, &ctx()).unwrap());
    assert!(row.contains("Verified · 11:08"), "{row}");
    assert!(!row.contains("Signed by"), "{row}");
}

#[test]
fn details_of_a_failed_job() {
    let mut p = presenter_with(vec![job(
        "f",
        "https://h.org/a/b.wav",
        StateInput::Failed {
            class: FailClass::Permanent,
            message: "404".into(),
        },
        1,
    )]);
    p.select(p.id_at(0));
    insta::assert_snapshot!(render_details(&p.details(&ctx()).unwrap()));
}

// ---------------------------------------------------------------- model

#[test]
fn newest_first_and_ids_are_stable_across_everything() {
    let mut p = presenter_with(vec![
        job("a", "https://h.org/a", StateInput::Queued, 10),
        job("b", "https://h.org/b", StateInput::Queued, 30),
        job("c", "https://h.org/c", StateInput::Queued, 20),
    ]);
    let names: Vec<_> = (0..3).map(|i| p.row(i, &ctx()).unwrap().name).collect();
    assert_eq!(names, ["b", "c", "a"]);
    let id_a = p.model().row_of("a").unwrap();
    let id_b = p.model().row_of("b").unwrap();

    // a newer job goes on top, ids of the others do not move
    p.apply([ev(
        11,
        Change::Added(Box::new(job(
            "d",
            "https://h.org/d",
            StateInput::Queued,
            40,
        ))),
    )]);
    assert_eq!(p.row(0, &ctx()).unwrap().name, "d");
    assert_eq!(p.model().row_of("a"), Some(id_a));
    assert_eq!(p.model().row_of("b"), Some(id_b));

    // a state change keeps the id, and so does a full resync
    p.apply([ev(
        12,
        Change::Changed(Box::new(job(
            "a",
            "https://h.org/a",
            StateInput::Paused,
            10,
        ))),
    )]);
    assert_eq!(p.model().row_of("a"), Some(id_a));
    p.apply([Input::Snapshot {
        epoch: "e2".into(),
        seq: 1,
        jobs: vec![
            job("a", "https://h.org/a", StateInput::Paused, 10),
            job("e", "https://h.org/e", StateInput::Queued, 50),
        ],
    }]);
    assert_eq!(
        p.model().row_of("a"),
        Some(id_a),
        "same job, same row after a resync"
    );
    assert_eq!(p.model().row_of("b"), None);
    assert_eq!(p.visible_len(), 2);
    assert_eq!(p.row(0, &ctx()).unwrap().name, "e");
    // ids of removed jobs are never reused
    let id_e = p.model().row_of("e").unwrap();
    assert!(id_e > id_a && id_e > id_b);
}

#[test]
fn events_already_in_the_snapshot_are_dropped_and_foreign_epochs_ask_for_a_snapshot() {
    let mut p = presenter_with(vec![job("a", "https://h.org/a", StateInput::Queued, 10)]);
    // seq 10 is the snapshot's cursor
    let stale = ev(10, Change::Removed("a".into()));
    assert!(!p.apply([stale]));
    assert_eq!(
        p.visible_len(),
        1,
        "an event at or below the cursor is already reflected"
    );
    let next = ev(11, Change::Removed("a".into()));
    assert!(!p.apply([next]));
    assert_eq!(p.visible_len(), 0);
    let foreign = Input::Event {
        epoch: "other".into(),
        seq: 1,
        change: Change::Added(Box::new(job("z", "https://h.org/z", StateInput::Queued, 1))),
    };
    assert!(
        p.apply([foreign]),
        "another daemon run needs a new snapshot"
    );
    assert_eq!(p.visible_len(), 0, "and the event is not applied");
    assert_eq!(p.model().cursor(), Some(&("e1".to_string(), 11)));
}

#[test]
fn progress_updates_the_row_without_touching_membership() {
    let mut p = presenter_with(vec![JobInput {
        size: Some(1_000_000),
        ..job("a", "https://h.org/a.bin", StateInput::Transferring, 10)
    }]);
    let rev = p.list_revision();
    p.apply([ev(
        11,
        Change::Progress(ProgressInput {
            key: "a".into(),
            bytes_done: 300_000,
            size: Some(1_000_000),
            speed_bps: 100,
            filename: "a.bin".into(),
            parts: vec![],
            torrent: None,
        }),
    )]);
    assert_eq!(p.list_revision(), rev, "progress never rebuilds the list");
    let r = p.row(0, &ctx()).unwrap();
    assert_eq!(r.figure, "0.3 of 1.0 MB");
    assert_eq!(r.speed, "100 B/s");
    // progress for a job we do not know is ignored
    p.apply([ev(
        12,
        Change::Progress(ProgressInput {
            key: "zzz".into(),
            bytes_done: 1,
            size: None,
            speed_bps: 0,
            filename: String::new(),
            parts: vec![],
            torrent: None,
        }),
    )]);
    assert_eq!(p.visible_len(), 1);
    // a late progress event after a pause must not show a speed
    p.apply([ev(
        13,
        Change::Changed(Box::new(job(
            "a",
            "https://h.org/a.bin",
            StateInput::Paused,
            10,
        ))),
    )]);
    p.apply([ev(
        14,
        Change::Progress(ProgressInput {
            key: "a".into(),
            bytes_done: 300,
            size: Some(1000),
            speed_bps: 500,
            filename: String::new(),
            parts: vec![],
            torrent: None,
        }),
    )]);
    assert_eq!(p.row(0, &ctx()).unwrap().speed, "");
}

// ---------------------------------------------------------------- filters

#[test]
fn every_state_is_in_exactly_one_filter() {
    let states = [
        StateInput::Queued,
        StateInput::Resolving,
        StateInput::Transferring,
        StateInput::Verifying,
        StateInput::Materialising,
        StateInput::Done,
        StateInput::Paused,
        StateInput::Waiting("x".into()),
        StateInput::Failed {
            class: FailClass::Local,
            message: String::new(),
        },
        StateInput::Cancelled,
    ];
    for s in &states {
        let hits: Vec<Filter> = Filter::ALL
            .iter()
            .copied()
            .filter(|f| *f != Filter::All && f.matches(s))
            .collect();
        assert_eq!(hits.len(), 1, "{s:?} is in {hits:?}");
        assert_eq!(hits[0], Filter::of_state(s));
        assert!(Filter::All.matches(s));
        assert!(
            !row_actions(s).is_empty(),
            "{s:?} offers at least one action"
        );
    }
}

fn row_actions(s: &StateInput) -> Vec<Action> {
    ndm_view::row::actions(s)
}

#[test]
fn counts_and_views() {
    let mut jobs = vec![llama(), done_job()];
    jobs.push(job(
        "w",
        "https://h.org/w",
        StateInput::Waiting("disk_space".into()),
        5,
    ));
    jobs.push(job("p", "https://h.org/p", StateInput::Paused, 6));
    jobs.push(job("c", "https://h.org/c", StateInput::Cancelled, 7));
    jobs.push(job(
        "f",
        "https://h.org/f",
        StateInput::Failed {
            class: FailClass::Transient,
            message: String::new(),
        },
        8,
    ));
    jobs.push(job("q", "https://h.org/q", StateInput::Queued, 9));
    let mut p = presenter_with(jobs);
    let counts: Vec<(String, usize)> = p
        .filters()
        .into_iter()
        .map(|f| (f.label, f.count))
        .collect();
    assert_eq!(
        counts,
        [
            ("All downloads".to_string(), 7),
            ("Downloading".to_string(), 1),
            ("Waiting".to_string(), 2),
            ("Paused".to_string(), 2),
            ("Failed".to_string(), 1),
            ("Done".to_string(), 1),
        ]
    );
    p.set_filter(Filter::Waiting);
    assert_eq!(p.visible_len(), 2);
    p.set_filter(Filter::Done);
    assert_eq!(p.visible_len(), 1);
    assert_eq!(
        p.row(0, &ctx()).unwrap().name,
        "debian-13.2.0-amd64-netinst.iso"
    );

    // a state change moves the row between views and updates counts
    p.set_filter(Filter::Paused);
    p.apply([ev(
        11,
        Change::Changed(Box::new(job(
            "p",
            "https://h.org/p",
            StateInput::Transferring,
            6,
        ))),
    )]);
    assert_eq!(p.visible_len(), 1);
    assert_eq!(p.count(Filter::Downloading), 2);
    assert_eq!(p.count(Filter::Paused), 1);
}

#[test]
fn search_finds_names_and_hosts() {
    let mut p = presenter_with(vec![
        llama(),
        done_job(),
        job(
            "u",
            "https://releases.ubuntu.com/ubuntu-26.04.iso",
            StateInput::Queued,
            5,
        ),
    ]);
    p.set_query("  LLAMA gguf ");
    assert_eq!(p.visible_len(), 1);
    p.set_query("debian.org");
    assert_eq!(p.visible_len(), 1);
    assert_eq!(
        p.row(0, &ctx()).unwrap().name,
        "debian-13.2.0-amd64-netinst.iso"
    );
    p.set_query("ubuntu");
    assert_eq!(p.visible_len(), 1);
    assert_eq!(p.filters()[0].count, 3, "counts ignore the search");
    p.set_query("nothing like this");
    assert_eq!(p.visible_len(), 0);
    assert_eq!(
        p.empty_text().unwrap(),
        "No downloads match \"nothing like this\"."
    );
    p.set_query("");
    assert_eq!(p.visible_len(), 3);
    assert_eq!(p.empty_text(), None);
    let q = job(
        "t",
        "https://example.com/Query?token=secret",
        StateInput::Queued,
        99,
    );
    p.apply([ev(11, Change::Added(Box::new(q)))]);
    p.set_query("secret");
    assert_eq!(
        p.visible_len(),
        0,
        "the query part of a link is not searched or shown"
    );
}

#[test]
fn empty_texts() {
    let mut p = Presenter::new();
    assert_eq!(
        p.empty_text().unwrap(),
        "No downloads yet. Add a link to get started."
    );
    p.set_filter(Filter::Failed);
    assert_eq!(p.empty_text().unwrap(), "Nothing here.");
}

// ---------------------------------------------------------------- selection, header, notices

#[test]
fn selection_survives_inserts_and_removals() {
    let mut p = presenter_with(vec![
        job("a", "https://h.org/a", StateInput::Queued, 10),
        job("b", "https://h.org/b", StateInput::Queued, 20),
        job("c", "https://h.org/c", StateInput::Queued, 30),
    ]);
    assert_eq!(
        p.select_relative(1),
        Some(0),
        "nothing selected: down picks the first row"
    );
    assert_eq!(p.select_relative(1), Some(1));
    let b = p.selected().unwrap();
    p.apply([ev(
        11,
        Change::Added(Box::new(job(
            "z",
            "https://h.org/z",
            StateInput::Queued,
            99,
        ))),
    )]);
    assert_eq!(
        p.selected(),
        Some(b),
        "an insert above does not move the selection"
    );
    assert_eq!(p.position_of(b), Some(2));
    assert_eq!(p.select_relative(10), Some(3), "clamped at the end");
    assert_eq!(p.select_relative(-100), Some(0), "clamped at the start");
    // removing the selected row selects the row that slides into its place
    p.select(Some(b));
    let below = p.id_at(p.position_of(b).unwrap() + 1);
    p.apply([ev(12, Change::Removed("b".into()))]);
    assert_eq!(p.selected(), below);
    // up with nothing selected picks the last row
    p.select(None);
    assert_eq!(p.select_relative(-1), Some(p.visible_len() - 1));
    assert!(Presenter::new().details(&ctx()).is_none());
}

#[test]
fn bulk_button_and_header_summary() {
    let mut p = presenter_with(vec![]);
    assert_eq!(p.summary(), "Nothing is downloading");
    let b = p.bulk();
    assert_eq!((b.label.as_str(), b.disabled), ("Pause all", true));

    let mut a = llama();
    a.speed_bps = 142_000_000;
    p.apply([ev(11, Change::Added(Box::new(a)))]);
    assert_eq!(p.summary(), "1 downloading · 142 MB/s in total");
    assert_eq!(p.bulk().action, Bulk::Pause);
    assert_eq!(p.pause_all_keys(), ["llama"]);

    p.apply([ev(
        12,
        Change::Changed(Box::new(JobInput {
            state: StateInput::Paused,
            ..llama()
        })),
    )]);
    let b = p.bulk();
    assert_eq!(
        (b.action, b.label.as_str(), b.disabled),
        (Bulk::Resume, "Resume all", false)
    );
    assert_eq!(p.resume_all_keys(), ["llama"]);
    assert!(p.pause_all_keys().is_empty());
}

#[test]
fn connection_banner() {
    let mut p = Presenter::new();
    assert_eq!(p.banner().unwrap(), "Connecting to the NDM service…");
    p.apply([Input::Connected]);
    assert_eq!(p.banner(), None);
    p.apply([Input::Disconnected {
        reason: "gone".into(),
    }]);
    assert_eq!(
        p.banner().unwrap(),
        "Can't reach the NDM service. Retrying…"
    );
    p.apply([Input::Connected]);
    assert_eq!(p.banner(), None);
}

#[test]
fn notices_for_finished_and_failed_but_not_for_the_first_snapshot() {
    let mut p = presenter_with(vec![
        llama(),
        job("x", "https://h.org/x.bin", StateInput::Transferring, 5),
        done_job(),
    ]);
    assert!(
        p.take_notices().is_empty(),
        "nothing is announced for what the snapshot already shows"
    );
    p.apply([ev(11, Change::Changed(Box::new(done_job_named("llama"))))]);
    p.apply([ev(
        12,
        Change::Changed(Box::new(job(
            "x",
            "https://h.org/x.bin",
            StateInput::Failed {
                class: FailClass::NeedsInput,
                message: "403".into(),
            },
            5,
        ))),
    )]);
    // pausing is not news, and a finished job changing again is not either
    p.apply([ev(13, Change::Changed(Box::new(done_job_named("llama"))))]);
    let n = p.take_notices();
    assert_eq!(n.len(), 2, "{n:?}");
    assert_eq!(
        n[0],
        Notice::Finished {
            name: "debian-13.2.0-amd64-netinst.iso".into(),
            folder: "/home/me/Downloads".into()
        }
    );
    assert_eq!(
        n[1],
        Notice::Failed {
            name: "x.bin".into(),
            reason: "The link expired. Open the page again to get a new one.".into()
        }
    );
    assert!(p.take_notices().is_empty());
}

fn done_job_named(key: &str) -> JobInput {
    JobInput {
        key: key.into(),
        ..done_job()
    }
}

#[test]
fn space_key_action() {
    let mut p = presenter_with(vec![llama(), done_job()]);
    p.select(p.id_at(0));
    assert_eq!(p.toggle_action().map(|x| x.1), Some(Action::Pause));
    p.select(p.id_at(1));
    assert_eq!(
        p.toggle_action().map(|x| x.1),
        None,
        "a finished download has nothing to toggle"
    );
}

// ---------------------------------------------------------------- scale

#[test]
fn ten_thousand_jobs_with_progress_everywhere() {
    let jobs: Vec<JobInput> = (0..10_000)
        .map(|i| JobInput {
            size: Some(1_000_000),
            ..job(
                &format!("j{i}"),
                &format!("https://h{}.org/f{i}.bin", i % 50),
                StateInput::Transferring,
                i,
            )
        })
        .collect();
    let mut p = presenter_with(jobs);
    assert_eq!(p.visible_len(), 10_000);
    let updates: Vec<Input> = (0..10_000u64)
        .map(|i| {
            ev(
                11 + i,
                Change::Progress(ProgressInput {
                    key: format!("j{i}"),
                    bytes_done: i,
                    size: Some(1_000_000),
                    speed_bps: 10,
                    filename: String::new(),
                    parts: vec![],
                    torrent: None,
                }),
            )
        })
        .collect();
    let t = std::time::Instant::now();
    p.apply(updates);
    assert!(
        t.elapsed().as_millis() < 500,
        "10,000 progress updates took {:?}",
        t.elapsed()
    );
    assert_eq!(p.summary(), "10,000 downloading · 100 kB/s in total");
}

#[cfg(feature = "wire")]
mod wire {
    use ndm_proto::wire::{JobView, PartView, ProgressView};
    use ndm_types::{JobId, JobRequest, JobState};
    use ndm_view::input::WAIT_DISK_SPACE;
    use ndm_view::{Change, Input, StateInput, wire};

    #[test]
    fn daemon_types_convert() {
        assert_eq!(WAIT_DISK_SPACE, ndm_types::WAIT_DISK_SPACE);
        assert_eq!(
            ndm_view::input::WAIT_TORRENT_ACTIVE,
            ndm_types::WAIT_TORRENT_ACTIVE
        );
        let id = JobId::new();
        let mut req =
            JobRequest::http_to_dir("https://user:pw@h.org/a/f.bin?token=1", "/dl").unwrap();
        req.expect = None;
        let v = JobView {
            id,
            state: JobState::Transferring,
            request: req,
            resolved: None,
            receipt: None,
            progress: ProgressView {
                job_id: id,
                bytes_done: 5,
                total: Some(10),
                phase: "transferring".into(),
                speed_bps: 3,
                filename: "f.bin".into(),
                parts: vec![PartView {
                    start: 0,
                    end: 10,
                    done: 5,
                    active: true,
                }],
                torrent: None,
            },
            torrent: None,
            automation: None,
            next_start_ms: None,
            created_at_ms: 1,
            updated_at_ms: 2,
        };
        let j = ndm_view::JobInput::from(&v);
        assert_eq!(j.key, id.to_string());
        assert_eq!(j.state, StateInput::Transferring);
        assert_eq!(
            (j.filename.as_str(), j.size, j.bytes_done, j.speed_bps),
            ("f.bin", Some(10), 5, 3)
        );
        assert_eq!(j.parts.len(), 1);
        assert_eq!(j.dest_dir, "/dl");
        let list = ndm_proto::wire::JobList {
            epoch: "e".into(),
            seq: 4,
            jobs: vec![v.clone()],
        };
        assert!(matches!(
            wire::snapshot(&list),
            Input::Snapshot { seq: 4, .. }
        ));
        let env = ndm_proto::wire::EventEnvelope {
            epoch: "e".into(),
            seq: 5,
            at_ms: 0,
            event: ndm_proto::wire::Event::JobChanged { job: v },
        };
        assert!(matches!(
            wire::event(&env),
            Some(Input::Event {
                seq: 5,
                change: Change::Changed(_),
                ..
            })
        ));
    }

    #[test]
    fn torrent_views_convert_with_files_and_live_numbers() {
        use ndm_types::torrent::{TorrentFile, TorrentInfo, TorrentLive};
        let id = JobId::new();
        let src = ndm_types::Source::magnet(
            "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=Pack",
        )
        .unwrap();
        let req = JobRequest::to_dir(src, "/dl");
        let info = TorrentInfo {
            info_hash: "c12fe1c06bba254a9dc9f519b335aa7c1367a88a".into(),
            info_hash_v2: None,
            name: "Pack".into(),
            piece_length: 16384,
            piece_count: 4,
            total_size: 300,
            private: false,
            files: vec![
                TorrentFile {
                    index: 0,
                    path: "a".into(),
                    size: 100,
                    selected: true,
                    first: false,
                },
                TorrentFile {
                    index: 1,
                    path: "b".into(),
                    size: 200,
                    selected: false,
                    first: false,
                },
            ],
        };
        let live = TorrentLive {
            peers: 7,
            seeds: 2,
            down_bps: 50,
            up_bps: 5,
            uploaded: 9,
            file_done: vec![40, 0],
            piece_map: vec![255, 0],
            seeding: false,
        };
        let v = ndm_proto::JobView {
            id,
            state: JobState::Transferring,
            request: req,
            resolved: None,
            receipt: None,
            progress: ndm_proto::ProgressView {
                job_id: id,
                bytes_done: 40,
                total: Some(100),
                phase: "transferring".into(),
                speed_bps: 50,
                filename: "Pack".into(),
                parts: vec![],
                torrent: Some(live.clone()),
            },
            torrent: Some(info),
            automation: None,
            next_start_ms: None,
            created_at_ms: 1,
            updated_at_ms: 2,
        };
        let j = ndm_view::JobInput::from(&v);
        assert_eq!(j.helpers, Some(ndm_view::Helpers::ThisDevice));
        let mut private = v.clone();
        private.torrent.as_mut().expect("torrent").private = true;
        assert_eq!(ndm_view::JobInput::from(&private).helpers, None);
        let t = j.torrent.expect("torrent");
        assert_eq!((t.name.as_str(), t.files.len()), ("Pack", 2));
        assert!(t.files[0].selected && !t.files[1].selected);
        assert_eq!(
            (t.live.peers, t.live.seeds, t.live.file_done.clone()),
            (7, 2, vec![40, 0])
        );
        // The `magnet:` link is what the row shows as its source.
        assert!(j.url.starts_with("magnet:?xt=urn:btih:"));
        let p = ndm_view::ProgressInput::from(&v.progress);
        assert_eq!(p.torrent.expect("live").peers, 7);
    }
}

#[test]
fn row_actions_per_state() {
    use ndm_view::row::{menu_actions, remove_needs_confirm, toggle_icon};
    let running = [
        StateInput::Queued,
        StateInput::Resolving,
        StateInput::Transferring,
        StateInput::Verifying,
        StateInput::Materialising,
    ];
    for s in &running {
        assert_eq!(toggle_icon(s), Some(Action::Pause), "{s:?}");
    }
    for s in [
        StateInput::Paused,
        StateInput::Waiting("disk_space".into()),
        StateInput::Cancelled,
    ] {
        assert_eq!(toggle_icon(&s), Some(Action::Resume), "{s:?}");
    }
    let failed = StateInput::Failed {
        class: FailClass::Transient,
        message: String::new(),
    };
    assert_eq!(toggle_icon(&failed), None, "failed rows have Try again");
    assert_eq!(toggle_icon(&StateInput::Done), None);

    // finished: the file can be shown; unfinished: no file to show yet
    assert_eq!(
        menu_actions(&StateInput::Done),
        vec![
            Action::ShowInFolder,
            Action::Remove,
            Action::MoveToTrash,
            Action::DeletePermanently
        ]
    );
    for s in running.iter().chain([&failed, &StateInput::Paused]) {
        assert_eq!(
            menu_actions(s),
            vec![
                Action::Remove,
                Action::MoveToTrash,
                Action::DeletePermanently
            ],
            "{s:?}"
        );
    }
    // only a finished download leaves the list without touching a file
    assert!(!remove_needs_confirm(&StateInput::Done));
    assert!(remove_needs_confirm(&StateInput::Paused));
    assert!(Action::DeletePermanently.is_danger());
    assert!(!Action::MoveToTrash.is_danger() && !Action::Remove.is_danger());
}

#[test]
fn every_action_and_bar_string_exists() {
    let s = ndm_view::Strings::en_us();
    for a in [
        Action::Pause,
        Action::Resume,
        Action::Cancel,
        Action::Remove,
        Action::ShowInFolder,
        Action::TryAgain,
        Action::MoveToTrash,
        Action::DeletePermanently,
    ] {
        let t = s.t(a.label_id());
        assert_ne!(t, a.label_id(), "{a:?} has a label");
    }
    assert_eq!(s.t("action-remove"), "Remove from list");
    assert_eq!(s.t("action-trash"), "Move to trash");
    assert_eq!(s.t("action-delete-permanently"), "Delete file permanently");
    assert_eq!(s.t("bar-trashed"), "Moved to trash");
    assert_eq!(s.t("bar-undo"), "Undo");
    for id in [
        "confirm-delete-title",
        "confirm-delete-yes",
        "confirm-delete-no",
        "action-more",
    ] {
        assert_ne!(s.t(id), id);
    }
    let body = s.f("confirm-delete-done", &[("name", "a.iso".into())]);
    assert!(
        body.contains("a.iso") && body.contains("can't be undone"),
        "{body}"
    );
    let body = s.f("confirm-delete-unfinished", &[("name", "a.iso".into())]);
    assert!(
        body.contains("a.iso") && body.contains("can't be undone"),
        "{body}"
    );
}

// ---------------------------------------------------------------- torrents

const MAGNET: &str =
    "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=Open+Textbooks";

fn tfile(index: u32, path: &str, size: u64, selected: bool) -> TorrentFileInput {
    TorrentFileInput {
        index,
        path: path.into(),
        size,
        selected,
        first: false,
    }
}

/// Six files, five selected, three of those finished; 12 peers; about four minutes to go.
fn textbooks() -> JobInput {
    let sizes = [
        400_000_000u64,
        300_000_000,
        500_000_000,
        400_000_000,
        400_000_000,
        50_000_000,
    ];
    let names = [
        "algebra.pdf",
        "calculus.pdf",
        "physics/mechanics.pdf",
        "physics/optics.pdf",
        "chemistry.pdf",
        "README.txt",
    ];
    let files: Vec<TorrentFileInput> = (0..6)
        .map(|i| tfile(i as u32, names[i], sizes[i], i != 4))
        .collect();
    // algebra, calculus, README done; mechanics 80%, optics 20%.
    let file_done = vec![
        400_000_000,
        300_000_000,
        400_000_000,
        80_000_000,
        0,
        50_000_000,
    ];
    let mut parts = Vec::new();
    let mut at = 0u64;
    for f in files.iter().filter(|f| f.selected) {
        parts.push(PartInput {
            start: at,
            end: at + f.size,
            done: file_done[f.index as usize],
            active: file_done[f.index as usize] < f.size,
            peer: false,
        });
        at += f.size;
    }
    JobInput {
        filename: "Open Textbooks".into(),
        size: Some(1_650_000_000),
        bytes_done: file_done.iter().sum(),
        speed_bps: 3_200_000,
        parts,
        torrent: Some(TorrentInput {
            name: "Open Textbooks".into(),
            info_hash: "c12fe1c06bba254a9dc9f519b335aa7c1367a88a".into(),
            files,
            limit_down: Some(2 << 20),
            limit_up: None,
            live: TorrentLiveInput {
                peers: 12,
                seeds: 3,
                down_bps: 3_200_000,
                up_bps: 120_000,
                file_done,
                piece_map: (0..256)
                    .map(|c| {
                        if c < 150 {
                            255
                        } else if c < 170 {
                            90
                        } else {
                            0
                        }
                    })
                    .collect(),
                seeding: false,
            },
        }),
        ..job("tb", MAGNET, StateInput::Transferring, 200)
    }
}

#[test]
fn a_torrent_row_reads_in_words() {
    let p = presenter_with(vec![textbooks()]);
    let vm = p.row(0, &ctx()).unwrap();
    assert_eq!(vm.name, "Open Textbooks");
    assert_eq!(
        vm.secondary_text(),
        "12 peers \u{b7} 3 of 5 files done \u{b7} 2 min left"
    );
    insta::assert_snapshot!(render_row(&vm));
}

#[test]
fn a_torrent_row_before_its_files_are_known() {
    let mut j = job("m", MAGNET, StateInput::Resolving, 1);
    let p = presenter_with(vec![j.clone()]);
    let vm = p.row(0, &ctx()).unwrap();
    assert_eq!(vm.name, "Open Textbooks", "the dn of the magnet link");
    assert_eq!(vm.secondary_text(), "Resolving\u{2026}");
    j.url = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a".into();
    let p = presenter_with(vec![j]);
    assert_eq!(p.row(0, &ctx()).unwrap().name, "Torrent c12fe1c0");
    // no peers yet while it transfers
    let mut t = textbooks();
    if let Some(x) = &mut t.torrent {
        x.live.peers = 0;
    }
    let p = presenter_with(vec![t]);
    assert!(
        p.row(0, &ctx())
            .unwrap()
            .secondary_text()
            .starts_with("Looking for peers"),
        "{}",
        p.row(0, &ctx()).unwrap().secondary_text()
    );
}

#[test]
fn the_bar_of_a_torrent_with_forty_files_has_sixteen_segments() {
    let files: Vec<TorrentFileInput> = (0..40)
        .map(|i| tfile(i, &format!("f{i}"), 1000, true))
        .collect();
    let parts: Vec<PartInput> = (0..40u64)
        .map(|i| PartInput {
            start: i * 1000,
            end: (i + 1) * 1000,
            done: if i < 10 { 1000 } else { 0 },
            active: false,
            peer: false,
        })
        .collect();
    let j = JobInput {
        size: Some(40_000),
        bytes_done: 10_000,
        speed_bps: 100,
        parts,
        torrent: Some(TorrentInput {
            name: "forty".into(),
            files,
            ..TorrentInput::default()
        }),
        ..job("forty", MAGNET, StateInput::Transferring, 1)
    };
    let p = presenter_with(vec![j]);
    let vm = p.row(0, &ctx()).unwrap();
    assert!(vm.segments.len() <= 16, "{}", vm.segments.len());
    let filled: f32 = vm.segments.iter().map(|s| s.share * s.fill).sum();
    assert!((filled - 0.25).abs() < 0.01, "{filled}");
}

#[test]
fn torrent_details_list_the_files_that_are_downloaded() {
    let mut p = presenter_with(vec![textbooks()]);
    p.select(p.id_at(0));
    let d = p.details(&ctx()).unwrap();
    assert_eq!(d.files_button.as_deref(), Some("Choose files…"));
    assert_eq!(d.files.len(), 5);
    assert!(d.parts.is_empty(), "the files are the parts");
    insta::assert_snapshot!(render_details(&d));
}

#[test]
fn progress_events_keep_the_file_list_and_update_the_numbers() {
    let mut p = presenter_with(vec![textbooks()]);
    p.apply([ev(
        11,
        Change::Progress(ProgressInput {
            key: "tb".into(),
            bytes_done: 1_600_000_000,
            size: Some(1_650_000_000),
            speed_bps: 1_000_000,
            filename: "Open Textbooks".into(),
            parts: vec![],
            torrent: Some(TorrentLiveInput {
                peers: 2,
                seeds: 1,
                file_done: vec![
                    400_000_000,
                    300_000_000,
                    500_000_000,
                    400_000_000,
                    0,
                    50_000_000,
                ],
                ..TorrentLiveInput::default()
            }),
        }),
    )]);
    let vm = p.row(0, &ctx()).unwrap();
    assert!(
        vm.secondary_text()
            .starts_with("2 peers \u{b7} 5 of 5 files done"),
        "{}",
        vm.secondary_text()
    );
}

#[test]
fn a_finished_torrent_offers_the_files_it_does_not_have() {
    let mut j = textbooks();
    j.state = StateInput::Done;
    j.receipt = Some(ReceiptInput {
        path: "/home/me/dl/Open Textbooks".into(),
        files: vec![0, 1, 2, 3, 5],
        size: 1_650_000_000,
        sha256: "aa".repeat(32),
        blake3: "bb".repeat(32),
        verified: None,
        from_cache: false,
        finished_at_ms: NOW - MIN * 5,
        publisher: None,
    });
    let mut pick = ndm_view::picker_of(&j).expect("files");
    pick.set_shown(false);
    assert_eq!(
        pick.selection().len(),
        5,
        "what is there cannot be unticked"
    );
    pick.click(4, false);
    assert_eq!(pick.missing(), [4]);

    let details = |j: JobInput| {
        let mut p = presenter_with(vec![j]);
        p.select(p.id_at(0));
        p.details(&ctx()).unwrap()
    };
    let d = details(j.clone());
    assert_eq!(d.files_button.as_deref(), Some("Get more files…"));
    assert!(d.files.iter().all(|f| f.fill == 1.0));
    for f in &mut j.torrent.as_mut().unwrap().files {
        f.selected = true;
    }
    assert_eq!(details(j).files_button, None, "it has them all");
}

#[test]
fn long_lists_are_cut_and_first_files_are_on_top() {
    let mut j = textbooks();
    let t = j.torrent.as_mut().unwrap();
    t.files = (0..40)
        .map(|i| tfile(i, &format!("e{i}.mkv"), 1_000, true))
        .collect();
    t.files[30].first = true;
    let mut p = presenter_with(vec![j]);
    p.select(p.id_at(0));
    let d = p.details(&ctx()).unwrap();
    assert_eq!((d.files.len(), d.files_more.as_str()), (6, "and 34 more"));
    assert!(d.files[0].first && d.files[0].name == "e30.mkv");
    assert!(d.files[0].playable);
    assert!(d.play);
}

#[test]
fn the_play_icon_is_there_only_when_it_works() {
    let vm = |name: &str, state: StateInput, change: fn(&mut JobInput)| {
        let mut j = job("v", "https://example.org/v", state, 1);
        j.filename = name.into();
        j.bytes_done = 5_000_000;
        j.play_early = true;
        change(&mut j);
        let mut p = presenter_with(vec![j]);
        p.select(p.id_at(0));
        (p.row(0, &ctx()).unwrap(), p.details(&ctx()).unwrap())
    };
    let shown = |name: &str, state: StateInput, change: fn(&mut JobInput)| {
        let (row, d) = vm(name, state, change);
        assert_eq!(row.play, d.play);
        assert_eq!(row.play, row.menu.contains(&Action::Play));
        row.play
    };
    assert!(shown("film.mkv", StateInput::Transferring, |_| {}));
    assert!(shown("song.flac", StateInput::Transferring, |_| {}));
    assert!(shown("film.mkv", StateInput::Done, |j| j.play_early = false));
    // Not asked for, nothing there yet, not possible, not running, not a video.
    assert!(!shown("film.mkv", StateInput::Transferring, |j| j
        .play_early =
        false));
    assert!(!shown("film.mkv", StateInput::Transferring, |j| j
        .bytes_done =
        0));
    assert!(!shown("film.mkv", StateInput::Transferring, |j| j
        .no_parts =
        true));
    assert!(!shown("film.mkv", StateInput::Queued, |_| {}));
    assert!(!shown("film.mkv", StateInput::Paused, |_| {}));
    assert!(!shown("disc.iso", StateInput::Transferring, |_| {}));

    // The tick: for a video on its way, showing how it is.
    let tick = |name: &str, state: StateInput, change: fn(&mut JobInput)| {
        vm(name, state, change).1.play_early
    };
    assert_eq!(
        tick("film.mkv", StateInput::Transferring, |_| {}),
        Some(true)
    );
    assert_eq!(
        tick("film.mkv", StateInput::Paused, |j| j.play_early = false),
        Some(false)
    );
    assert_eq!(tick("disc.iso", StateInput::Transferring, |_| {}), None);
    assert_eq!(tick("film.mkv", StateInput::Done, |_| {}), None);
}

#[test]
fn a_server_that_cannot_send_parts_is_mentioned_while_it_matters() {
    let note = |name: &str, state: StateInput, no_parts: bool| {
        let mut j = job("v", "https://example.org/v", state, 1);
        j.filename = name.into();
        j.no_parts = no_parts;
        let mut p = presenter_with(vec![j]);
        p.select(p.id_at(0));
        let d = p.details(&ctx()).unwrap();
        assert!(
            !no_parts || d.play_early.is_none(),
            "no tick that cannot work"
        );
        d.server_note
    };
    let film = note("film.mkv", StateInput::Transferring, true);
    assert!(film.contains("play it once it has finished") && film.contains("starts over"));
    let disc = note("disc.iso", StateInput::Transferring, true);
    assert!(disc.contains("starts over") && !disc.contains("play"));
    assert_eq!(note("film.mkv", StateInput::Transferring, false), "");
    assert_eq!(note("film.mkv", StateInput::Done, true), "");
}

#[test]
fn torrent_details_carry_the_job_limits_and_other_jobs_do_not() {
    let mut p = presenter_with(vec![textbooks()]);
    p.select(p.id_at(0));
    let l = p.details(&ctx()).unwrap().limits.expect("limits");
    assert_eq!((l.down.as_str(), l.up.as_str()), ("2M", ""));
    assert!(l.editable);
    assert_eq!(
        (l.down_label.as_str(), l.placeholder.as_str()),
        ("Download limit", "no limit")
    );
    let mut p = presenter_with(vec![llama()]);
    p.select(p.id_at(0));
    assert!(p.details(&ctx()).unwrap().limits.is_none());
}

// ------------------------------------------------------------- automation

fn waiting(reason: &str) -> JobInput {
    job(
        "w",
        "https://example.com/new-thing.zip",
        StateInput::Waiting(reason.into()),
        1,
    )
}

#[test]
fn waiting_rows_say_why_and_when() {
    let midnight = NOW - (12 * 60 + 8) * MIN;
    let hours = |h: i64, m: i64| midnight + (h * 60 + m) * MIN;
    let cases = [
        ("unmetered network", "unmetered_network".to_string()),
        ("power", "power".to_string()),
        ("start today", format!("start_at:{}", hours(23, 15))),
        ("start tomorrow", format!("start_at:{}", hours(25, 0))),
        ("start later", format!("start_at:{}", hours(5 * 24 + 1, 0))),
        ("window tomorrow", format!("window:{}", hours(25, 0))),
        ("window today", format!("window:{}", hours(22, 30))),
        ("disk", "disk_space".to_string()),
        ("something else", "odd_reason".to_string()),
    ];
    let mut out = String::new();
    for (title, reason) in cases {
        out += &format!("--- {title}\n{}\n", row_of(waiting(&reason)));
    }
    insta::assert_snapshot!(out);
}

#[test]
fn a_scheduled_job_offers_start_now_and_resume_all_leaves_it_alone() {
    use ndm_view::row;
    let scheduled = StateInput::Waiting("power".into());
    assert_eq!(
        row::actions(&scheduled),
        vec![Action::StartNow, Action::Cancel]
    );
    assert_eq!(Action::StartNow.label_id(), "action-start-now");
    let disk = StateInput::Waiting("disk_space".into());
    assert_eq!(row::actions(&disk), vec![Action::Resume, Action::Cancel]);

    let p = presenter_with(vec![
        waiting("power"),
        JobInput {
            key: "w2".into(),
            ..waiting("disk_space")
        },
        JobInput {
            key: "p".into(),
            ..job("p", "https://example.com/p", StateInput::Paused, 2)
        },
    ]);
    let keys = p.resume_all_keys();
    assert_eq!(keys.len(), 2);
    assert!(!keys.contains(&"w".to_string()));
}

#[test]
fn the_wait_codes_match_the_daemons() {
    use ndm_types::automation as a;
    assert_eq!(ndm_view::input::WAIT_UNMETERED, a::WAIT_UNMETERED);
    assert_eq!(ndm_view::input::WAIT_POWER, a::WAIT_POWER);
    assert_eq!(ndm_view::input::WAIT_START_AT, a::WAIT_START_AT);
    assert_eq!(ndm_view::input::WAIT_WINDOW, a::WAIT_WINDOW);
    for r in [
        a::wait_start_at(5),
        a::wait_window(6),
        a::WAIT_POWER.to_string(),
        a::WAIT_UNMETERED.to_string(),
        "disk_space".to_string(),
        "start_at:x".to_string(),
    ] {
        assert_eq!(
            ndm_view::input::is_automation_wait(&r),
            a::is_automation_wait(&r),
            "{r}"
        );
    }
}

#[test]
fn the_add_form_carries_when_and_the_conditions() {
    let s = Strings::en_us();
    let mut f = AddForm::new("/home/me/dl");
    f.set_link("https://h.org/a/file.bin");
    assert_eq!(
        f.submit(&s, None).unwrap().schedule,
        ScheduleRequest::default()
    );
    f.schedule_mut().set_unmetered(true);
    f.schedule_mut().set_when(When::At);
    assert_eq!(
        f.submit(&s, None).unwrap_err(),
        "Enter the time as hours and minutes, for example 01:30."
    );
    f.schedule_mut().set_at_text("01:00");
    f.schedule_mut().set_on_power(true);
    assert_eq!(
        f.submit(&s, None).unwrap().schedule,
        ScheduleRequest {
            at_minutes: Some(60),
            in_window: false,
            unmetered: true,
            on_power: true
        }
    );
    f.schedule_mut().set_when(When::Window);
    assert!(f.submit(&s, None).unwrap().schedule.in_window);
}

fn page_input() -> AutomationInput {
    let midnight = NOW - (12 * 60 + 8) * MIN;
    AutomationInput {
        windows: vec![
            WindowInput {
                id: 1,
                days: ["mon", "tue", "wed", "thu", "fri"]
                    .map(String::from)
                    .to_vec(),
                start_min: 60,
                end_min: 420,
                cap_bps: Some(5_000_000),
            },
            WindowInput {
                id: 2,
                days: ["sat", "sun"].map(String::from).to_vec(),
                start_min: 0,
                end_min: 0,
                cap_bps: None,
            },
            WindowInput {
                id: 3,
                days: ["mon", "wed", "fri"].map(String::from).to_vec(),
                start_min: 22 * 60,
                end_min: 2 * 60,
                cap_bps: None,
            },
        ],
        default_unmetered: true,
        default_on_power: false,
        watch: vec![
            WatchInput {
                id: 1,
                path: "/home/me/Drop".into(),
                dest: Some("/home/me/models".into()),
            },
            WatchInput {
                id: 2,
                path: "/home/me/Torrents".into(),
                dest: None,
            },
        ],
        window_open: Some(false),
        window_changes_at_ms: Some(midnight + 25 * 60 * MIN),
        cap_bps: None,
        metered: Some(true),
        on_battery: Some(true),
    }
}

#[test]
fn the_automation_page_reads_in_words() {
    let s = Strings::en_us();
    let vm = page_input().view(&s, &ctx());
    let mut out = String::new();
    for w in &vm.windows {
        out += &format!("window {}: {} | {}\n", w.id, w.text, w.detail);
    }
    out += &format!(
        "status: {:?}\ncap now: {:?}\nnotes: {:?}\n",
        vm.window_status, vm.cap_now, vm.notes
    );
    for w in &vm.watch {
        out += &format!("watch {}: {} | {}\n", w.id, w.text, w.detail);
    }
    insta::assert_snapshot!(out);
    // Open, with a cap in force.
    let mut open = page_input();
    open.window_open = Some(true);
    open.window_changes_at_ms = Some(NOW + 90 * MIN);
    open.cap_bps = Some(5_000_000);
    let vm = open.view(&s, &ctx());
    assert_eq!(
        vm.window_status.as_deref(),
        Some("The window is open. It closes at 13:38.")
    );
    assert_eq!(
        vm.cap_now.as_deref(),
        Some("Downloads are limited to 5.0 MB/s while the window is open.")
    );
    // No window at all: nothing to say.
    let none = AutomationInput::default().view(&s, &ctx());
    assert!(none.window_status.is_none() && none.windows.is_empty());
}

#[test]
fn a_new_window_is_checked_in_words() {
    let s = Strings::en_us();
    let f = WindowForm {
        days: DaysPreset::Weekdays,
        from: "01:00".into(),
        to: "07:00".into(),
        cap: "5".into(),
    };
    let r = f.request(&s).unwrap();
    assert_eq!(
        (r.days, r.start_min, r.end_min, r.cap_bps),
        ("weekdays", 60, 420, Some(5_000_000))
    );
    let bad = WindowForm {
        from: "one".into(),
        ..f
    };
    assert_eq!(
        bad.request(&s).unwrap_err(),
        "Enter the times as hours and minutes, for example 01:00 and 07:00."
    );
}

#[test]
fn the_wire_view_becomes_the_page_input() {
    use ndm_proto::{AutomationStatus, AutomationView};
    use ndm_types::automation::{ConditionDefaults, TimeWindow, WatchFolder, Weekdays, WindowDef};
    let v = AutomationView {
        windows: vec![WindowDef {
            id: 4,
            window: TimeWindow {
                days: Weekdays::WEEKEND,
                start_min: 60,
                end_min: 120,
            },
            cap_bps: Some(9),
        }],
        defaults: ConditionDefaults {
            unmetered: true,
            on_power: false,
        },
        watch: vec![WatchFolder {
            id: 2,
            path: "/w".into(),
            dest: None,
            done_dir: None,
        }],
        status: AutomationStatus {
            window_open: Some(true),
            ..AutomationStatus::default()
        },
    };
    let i = AutomationInput::from(&v);
    assert_eq!(i.windows[0].days, ["sat", "sun"]);
    assert!(i.default_unmetered && !i.default_on_power);
    assert_eq!((i.watch[0].id, i.window_open), (2, Some(true)));
}

#[test]
fn pause_all_leaves_downloads_that_would_start_over() {
    let one = |key: &str, no_parts: bool, bytes: u64| {
        let mut j = job(key, "https://example.org/v", StateInput::Transferring, 1);
        j.no_parts = no_parts;
        j.bytes_done = bytes;
        j
    };
    let p = presenter_with(vec![
        one("a", false, 9),
        one("b", true, 9),
        one("c", true, 0),
    ]);
    let mut keys = p.pause_all_keys();
    keys.sort();
    assert_eq!(keys, ["a", "c"], "nothing is lost of c yet");
    let note = p.pause_all_note().expect("said");
    assert!(note.starts_with("1 download keeps running"), "{note}");

    // Only such downloads: the button still answers.
    let p = presenter_with(vec![one("b", true, 9)]);
    assert!(p.pause_all_keys().is_empty() && !p.bulk().disabled);
    let p = presenter_with(vec![one("a", false, 9)]);
    assert_eq!(p.pause_all_note(), None);
}

#[test]
fn a_refused_certificate_is_not_called_a_missing_file() {
    let row = |message: String| {
        row_of(JobInput {
            state: StateInput::Failed {
                class: FailClass::Permanent,
                message,
            },
            ..llama()
        })
    };
    let refused = row(format!("{}: unknown issuer", ndm_types::TLS_FAILED));
    assert!(refused.contains("could not prove who it is"), "{refused}");
    assert!(row("HTTP 404".into()).contains("not at that link any more"));
}

#[test]
fn a_download_shared_by_devices_says_who_fetched_what() {
    let part = |start: u64, end: u64, done: u64| PartInput {
        start,
        end,
        done,
        active: done < end - start,
        peer: false,
    };
    let base = llama();
    let size = base.size.unwrap();
    let half = size / 2;
    let list = |together: Option<ndm_view::TogetherInput>, state: StateInput| {
        let mut p = presenter_with(vec![JobInput {
            together,
            state,
            parts: vec![part(0, half, half), part(half, size, 10)],
            ..base.clone()
        }]);
        let id = p.id_at(0).unwrap();
        p.select(Some(id));
        let (row, d) = (p.row(0, &ctx()).unwrap(), p.details(&ctx()).unwrap());
        (row, d)
    };
    let shared = ndm_view::TogetherInput {
        note: None,
        devices: vec![("desk".into(), 299), ("server".into(), 101)],
        theirs: vec![(0, half / 2)],
    };
    let (row, d) = list(Some(shared.clone()), StateInput::Transferring);
    assert!(
        row.secondary_text().contains("2 devices"),
        "{}",
        row.secondary_text()
    );
    assert_eq!(d.parts_summary, "2 devices");
    assert!(d.parts.is_empty() && d.server_note.is_empty());
    let by = |d: &ndm_view::DetailsVm| {
        let f = d.facts.iter().find(|f| f.label == "Fetched by");
        f.map(|f| f.value.clone())
    };
    assert_eq!(by(&d).as_deref(), Some("desk 75%, server 25%"));

    let alone = ndm_view::TogetherInput {
        note: Some("Only this device: the file is small".into()),
        ..ndm_view::TogetherInput::default()
    };
    let (_, d) = list(Some(alone.clone()), StateInput::Transferring);
    assert_eq!(d.server_note, "Only this device: the file is small.");
    let (_, d) = list(Some(alone), StateInput::Done);
    assert!(d.server_note.is_empty());
    assert_eq!(
        by(&d).as_deref(),
        Some("Only this device: the file is small")
    );
    let (_, d) = list(None, StateInput::Transferring);
    assert!(by(&d).is_none() && !d.parts.is_empty());
}

/// A video in pieces has no size until the end: the percentage comes from its one
/// part, which stands for the playing time, and it can be played from its first piece.
#[test]
fn a_video_in_pieces_shows_how_far_it_is() {
    let mut j = job(
        "v",
        "https://example.com/film/master.m3u8",
        StateInput::Transferring,
        100,
    );
    j.filename = "film.mp4".into();
    j.bytes_done = 30_000_000;
    j.parts = vec![part(0, 120_000_000, 30_000_000)];
    j.in_pieces = true;
    j.speed_bps = 1_000_000;
    let mut ending = j.clone();
    let mut starting = j.clone();
    starting.bytes_done = 0;
    starting.parts = Vec::new();
    let p = presenter_with(vec![j]);
    let row = p.row(0, &ctx()).unwrap();
    assert_eq!((row.percent.as_str(), row.play), ("25%", true));
    let words = |r: &RowVm| {
        r.secondary
            .iter()
            .map(|r| r.text.as_str())
            .collect::<String>()
    };
    assert!(words(&row).contains("2 min left"), "{row:?}");
    assert!(!presenter_with(vec![starting]).row(0, &ctx()).unwrap().play);
    // Its likely size is reached, and it still goes on.
    ending.parts = vec![part(0, 120_000_000, 120_000_000)];
    let row = presenter_with(vec![ending]).row(0, &ctx()).unwrap();
    assert!(!words(&row).contains("Starting"), "{row:?}");
}

/// The context of a person with a second device.
fn paired() -> ViewCtx {
    ViewCtx {
        other_devices: true,
        ..ctx()
    }
}

/// The choice of who helps, as the row's menu and the details offer it.
fn who_helps(j: JobInput, ctx: &ViewCtx) -> (Vec<Action>, Option<String>) {
    let mut p = presenter_with(vec![j]);
    p.select(p.id_at(0));
    let row = p.row(0, ctx).unwrap();
    let d = p.details(ctx).unwrap();
    assert_eq!(row.menu, d.menu, "the same entries in both");
    let switch = |a: &Action| matches!(a, Action::UseAllDevices | Action::OnlyThisDevice);
    if let Some(at) = row.menu.iter().position(switch) {
        assert_eq!(row.menu[at + 1], Action::Remove, "right before Remove");
    }
    let said = d.facts.iter().find(|f| f.label == "Devices");
    (
        row.menu.into_iter().filter(|a| switch(a)).collect(),
        said.map(|f| f.value.clone()),
    )
}

fn every_state() -> Vec<(StateInput, bool)> {
    vec![
        (StateInput::Queued, true),
        (StateInput::Resolving, true),
        (StateInput::Transferring, true),
        (StateInput::Paused, true),
        (StateInput::Waiting("disk space".into()), true),
        (
            StateInput::Failed {
                class: FailClass::Transient,
                message: "gone".into(),
            },
            true,
        ),
        (StateInput::Verifying, false),
        (StateInput::Materialising, false),
        (StateInput::Done, false),
        (StateInput::Cancelled, false),
    ]
}

#[test]
fn other_devices_can_be_let_help_and_let_go() {
    let kinds: [fn(&mut JobInput); 2] = [|_| {}, |j| j.torrent = Some(TorrentInput::default())];
    let choices = [
        (
            Helpers::ThisDevice,
            Action::UseAllDevices,
            "Only this device",
        ),
        (Helpers::All, Action::OnlyThisDevice, "All my devices"),
        (
            Helpers::Chosen,
            Action::OnlyThisDevice,
            "Only the chosen devices",
        ),
    ];
    for (state, open) in every_state() {
        for kind in kinds {
            for (helpers, entry, words) in choices {
                let mut j = job("a", "https://example.org/a.bin", state.clone(), 1);
                j.helpers = Some(helpers);
                kind(&mut j);
                let want = if open {
                    (vec![entry], Some(words.to_owned()))
                } else {
                    (Vec::new(), None)
                };
                assert_eq!(
                    who_helps(j.clone(), &paired()),
                    want,
                    "{state:?} {helpers:?}"
                );
                // Nobody else to ask.
                assert_eq!(who_helps(j, &ctx()), (Vec::new(), None), "{state:?}");
            }
        }
    }
}

#[test]
fn a_video_in_pieces_and_a_copy_have_no_choice_of_helpers() {
    for (state, _) in every_state() {
        for helpers in [Helpers::ThisDevice, Helpers::All] {
            let mut video = job("v", "https://example.org/v.m3u8", state.clone(), 1);
            video.in_pieces = true;
            video.helpers = Some(helpers);
            assert_eq!(who_helps(video, &paired()), (Vec::new(), None), "{state:?}");
        }
        let mut copy = job("c", "device://Desk", state.clone(), 1);
        copy.helpers = None;
        assert_eq!(who_helps(copy, &paired()), (Vec::new(), None), "{state:?}");
    }
    assert_eq!(Action::UseAllDevices.label_id(), "action-all-devices");
    let s = Strings::en_us();
    assert_eq!(s.t(Action::UseAllDevices.label_id()), "Use all my devices");
    assert_eq!(s.t(Action::OnlyThisDevice.label_id()), "Only this device");
}

#[test]
fn all_my_devices_is_not_offered_for_a_private_torrent_or_a_video_in_pieces() {
    let mut f = AddForm::new("/tmp");
    f.set_link("https://example.org/a.bin");
    assert!(f.offers_all_devices());
    f.set_link("https://example.org/v.m3u8");
    assert!(!f.offers_all_devices());
    f.set_link("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567");
    assert!(
        f.is_torrent() && f.offers_all_devices(),
        "a torrent may share"
    );
    f.set_preview("a", Vec::new());
    f.set_private(true);
    assert!(!f.offers_all_devices());
    f.set_link("https://example.org/a.bin");
    assert!(f.offers_all_devices(), "another link is not that torrent");
}

#[test]
fn a_download_with_all_its_bytes_is_saving_the_file() {
    let j = |bytes_done, speed_bps| JobInput {
        size: Some(1_000_000),
        bytes_done,
        speed_bps,
        ..job("a", "https://h.org/a.bin", StateInput::Transferring, 1)
    };
    let p = presenter_with(vec![j(1_000_000, 5_000)]);
    let row = p.row(0, &ctx()).unwrap();
    assert!(row.secondary_text().contains("Saving the file"), "{row:?}");
    assert_eq!(row.speed, "");
    let p = presenter_with(vec![j(400_000, 0)]);
    let row = p.row(0, &ctx()).unwrap();
    assert!(row.secondary_text().contains("Waiting for data"), "{row:?}");
}
