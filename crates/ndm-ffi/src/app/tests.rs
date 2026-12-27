//! The core against a local server, with a folder in place of MediaStore.

use std::path::Path;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Response, StatusCode, header};

use super::*;
use crate::PickOp;
use crate::publish::tests::FakeHost;

#[derive(Default)]
struct Seen {
    rows: Mutex<HashMap<u64, Row>>,
    ids: Mutex<Vec<u64>>,
    header: Mutex<Option<Header>>,
    activity: Mutex<Activity>,
    notices: Mutex<Vec<Notice>>,
    details: Mutex<Option<Details>>,
    messages: Mutex<Vec<String>>,
    devices: Mutex<Option<Devices>>,
}

impl Listener for Seen {
    fn on_list(&self, u: ListUpdate) {
        if let Some(ids) = u.ids {
            *lock(&self.ids) = ids;
        }
        lock(&self.rows).extend(u.changed.into_iter().map(|r| (r.id, r)));
        *lock(&self.header) = Some(u.header);
    }
    fn on_details(&self, d: Option<Details>) {
        *lock(&self.details) = d;
    }
    fn on_activity(&self, a: Activity) {
        *lock(&self.activity) = a;
    }
    fn on_speed(&self, s: Option<Speed>) {
        if let Some(s) = s {
            assert_eq!(s.bars.len(), 60);
        }
    }
    fn on_devices(&self, d: Devices) {
        *lock(&self.devices) = Some(d);
    }
    fn on_notice(&self, n: Notice) {
        lock(&self.notices).push(n);
    }
    fn on_message(&self, text: String) {
        lock(&self.messages).push(text);
    }
    fn on_changed(&self) {}
}

impl Seen {
    fn first(&self) -> Option<Row> {
        let id = *lock(&self.ids).first()?;
        lock(&self.rows).get(&id).cloned()
    }
}

fn data() -> Bytes {
    (0..6_000_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect()
}

#[derive(Clone)]
struct Served {
    data: Bytes,
    ranges: bool,
    /// Milliseconds between two pieces of 64 KiB on a connection.
    pace: Arc<AtomicU64>,
}

/// Slow enough to be interrupted.
async fn serve(State(s): State<Served>, h: HeaderMap) -> Response<Body> {
    let len = s.data.len();
    let range = h
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .filter(|_| s.ranges);
    let (from, to) = match range {
        Some((a, b)) => (
            a.parse().unwrap(),
            b.parse::<usize>().map_or(len, |b| (b + 1).min(len)),
        ),
        None => (0, len),
    };
    let mut r = Response::builder()
        .header(header::ETAG, "\"v1\"")
        .header(header::CONTENT_LENGTH, to - from);
    if s.ranges {
        r = r.header(header::ACCEPT_RANGES, "bytes");
    }
    if range.is_some() {
        r = r.status(StatusCode::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {from}-{}/{len}", to - 1),
        );
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    tokio::spawn(async move {
        let mut at = from;
        while at < to {
            let end = (at + 65_536).min(to);
            if tx.send(Ok(s.data.slice(at..end))).await.is_err() {
                return;
            }
            at = end;
            tokio::time::sleep(Duration::from_millis(s.pace.load(Ordering::Relaxed))).await;
        }
    });
    let stream = futures_stream(rx);
    r.body(Body::from_stream(stream)).unwrap()
}

fn futures_stream(
    rx: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> {
    futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|v| (v, rx)) })
}

struct World {
    _tmp: tempfile::TempDir,
    server: tokio::runtime::Runtime,
    base: String,
    pace: Arc<AtomicU64>,
    host: Arc<FakeHost>,
    cfg: CoreConfig,
}

fn world(ranges: bool) -> World {
    let tmp = tempfile::tempdir().unwrap();
    let server = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let l = server
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let pace = Arc::new(AtomicU64::new(300));
    let state = Served {
        data: data(),
        ranges,
        pace: Arc::clone(&pace),
    };
    server.spawn(async move {
        let app = axum::Router::new()
            .route("/{name}", axum::routing::get(serve))
            .with_state(state);
        axum::serve(l, app).await.unwrap();
    });
    let host = Arc::new(FakeHost::new(tmp.path().join("public")));
    let dir = |n: &str| tmp.path().join(n).display().to_string();
    let cfg = CoreConfig {
        data_dir: dir("data"),
        download_dir: dir("app"),
        version: "1".into(),
        has_trash: true,
        start_paused: false,
        closed_world: true,
    };
    World {
        _tmp: tmp,
        server,
        base,
        pace,
        host,
        cfg,
    }
}

impl World {
    fn open(&self) -> (Arc<Core>, Arc<Seen>) {
        let seen = Arc::new(Seen::default());
        let core = Core::open(
            self.cfg.clone(),
            Arc::clone(&self.host) as _,
            Arc::clone(&seen) as _,
        )
        .unwrap();
        (core, seen)
    }

    fn run<F: Future>(&self, f: F) -> F::Output {
        self.server.block_on(f)
    }
}

fn wait(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `n` files, and none of them still being written (`FakeHost` keeps a `.pending` beside it).
fn has_finished(dir: &Path, n: usize) -> bool {
    std::fs::read_dir(dir).is_ok_and(|d| {
        let names: Vec<_> = d.flatten().map(|f| f.path()).collect();
        names.len() == n
            && names
                .iter()
                .all(|p| p.extension().is_none_or(|e| e != "pending"))
    })
}

fn only_file(dir: &Path) -> Vec<u8> {
    let files: Vec<_> = std::fs::read_dir(dir).unwrap().collect();
    assert_eq!(files.len(), 1);
    std::fs::read(files[0].as_ref().unwrap().path()).unwrap()
}

fn add(w: &World, core: &Core, name: &str) {
    let sheet = core.new_add_sheet();
    let f = sheet.set_link(format!("{}/{name}", w.base));
    assert!(f.can_submit, "{f:?}");
    let r = w.run(sheet.submit());
    assert!(r.added && r.note.is_none(), "{r:?}");
}

/// Close a core and wait until its database is free again.
fn close(core: Arc<Core>) {
    let weak = Arc::downgrade(&core);
    let tasks = Arc::downgrade(&core.rt.alive);
    if let Some(f) = lock(&core.follower).take() {
        f.abort();
    }
    drop(core);
    wait("the core to go away", || {
        weak.strong_count() == 0 && tasks.strong_count() == 0
    });
}

#[test]
fn one_of_its_own_tasks_may_be_the_last_to_let_go() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let rt = Arc::new(Rt::new(rt));
    let (tasks, last) = (Arc::downgrade(&rt.alive), Arc::clone(&rt));
    let (tx, rx) = std::sync::mpsc::channel();
    rt.spawn(async move {
        while Arc::strong_count(&last) > 1 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        drop(last);
        tx.send(()).unwrap();
    });
    drop(rt);
    // Without a panic it gets as far as this.
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    wait("the tasks to end", || tasks.strong_count() == 0);
}

#[test]
fn a_download_ends_in_the_public_folder() {
    let w = world(true);
    let (core, seen) = w.open();
    add(&w, &core, "film.mkv");
    wait("progress", || {
        seen.first()
            .is_some_and(|r| r.moving && !r.percent.is_empty())
    });
    assert_eq!(seen.first().unwrap().kind, FileKind::Video);
    assert_eq!(lock(&seen.activity).active, 1);
    core.show_details(Some(seen.first().unwrap().id));
    wait("the end", || {
        seen.first()
            .is_some_and(|r| r.menu.first().is_some_and(|m| m.action == Action::Open))
    });
    assert_eq!(only_file(&w.host.dir), data());
    assert_eq!(std::fs::read_dir(&w.cfg.download_dir).unwrap().count(), 0);
    wait("details", || {
        lock(&seen.details)
            .as_ref()
            .is_some_and(|d| d.facts.iter().any(|f| f.value == "Downloads/1-film.mkv"))
    });
    wait("the notice", || !lock(&seen.notices).is_empty());
    assert!(lock(&seen.notices)[0].text.contains("saved in Downloads"));
    assert_eq!(lock(&seen.activity).active, 0);
    // Playing goes to the published file.
    let id = seen.first().unwrap().id;
    assert!(matches!(
        w.run(core.act(id, Action::Play, false)),
        ActResult::Open { target } if target.mime.as_deref() == Some("video/x-matroska")
    ));
    // Trash, undo, trash for good.
    let r = w.run(core.act(id, Action::MoveToTrash, false));
    let ActResult::Trashed { key, .. } = r else {
        panic!("{r:?}")
    };
    wait("the row to go", || lock(&seen.ids).is_empty());
    w.run(core.undo_trash(key.clone()));
    wait("the row to return", || !lock(&seen.ids).is_empty());
    let id = seen.first().unwrap().id;
    w.run(core.act(id, Action::MoveToTrash, false));
    w.run(core.finish_trash(key));
    wait("the row to go", || lock(&seen.ids).is_empty());
    assert!(core.store.list_jobs().unwrap().is_empty());
}

#[test]
fn stop_and_resume_keep_what_is_there() {
    let w = world(true);
    let (core, seen) = w.open();
    add(&w, &core, "a.bin");
    wait("progress", || {
        seen.first()
            .is_some_and(|r| r.moving && !r.percent.is_empty())
    });
    w.run(core.stop("the phone is offline".into()));
    wait("the stopped row", || {
        seen.first().is_some_and(|r| {
            r.secondary
                .iter()
                .any(|s| s.text.contains("the phone is offline"))
        })
    });
    {
        let a = lock(&seen.activity);
        assert!(a.active == 0 && a.stopped_with_work, "{a:?}");
    }
    let id = core.store.list_jobs().unwrap()[0].id;
    let kept: u64 = core
        .store
        .load_segments(id)
        .unwrap()
        .iter()
        .map(|s| s.done)
        .sum();
    assert!(kept > 0);
    w.run(core.resume());
    wait("the end", || !lock(&seen.notices).is_empty());
    assert_eq!(only_file(&w.host.dir), data());
    let r = core.store.get_receipt(id).unwrap().unwrap();
    assert_eq!(r.restarts, 0);
    assert!(lock(&seen.messages).is_empty());
}

#[test]
fn a_download_that_waits_for_the_phone_to_cool_says_so() {
    let w = world(true);
    let (core, seen) = w.open();
    add(&w, &core, "a.bin");
    wait("progress", || seen.first().is_some_and(|r| r.moving));
    w.run(core.stop(crate::text("wait-hot")));
    let said = "Waiting: your phone is too hot. It continues by itself when it has cooled down.";
    wait("the stopped row", || {
        seen.first()
            .is_some_and(|r| r.secondary.iter().any(|s| s.text == said))
    });
    assert_eq!(crate::text("notify-hot"), said);
}

#[test]
fn a_new_process_goes_on_and_publishes_what_was_left() {
    let mut w = world(true);
    let (core, seen) = w.open();
    add(&w, &core, "a.bin");
    wait("a checkpoint", || {
        let id = core.store.list_jobs().unwrap()[0].id;
        core.store
            .load_segments(id)
            .unwrap()
            .iter()
            .any(|s| s.done > 0)
    });
    // It must not finish while it is being closed.
    w.pace.store(60_000, Ordering::Relaxed);
    // No stop: like a kill, only the checkpoints are there.
    close(core);
    w.pace.store(300, Ordering::Relaxed);
    drop(seen);
    // Ended by the person: nothing starts by itself.
    w.cfg.start_paused = true;
    let (core, seen) = w.open();
    wait("the paused row", || {
        seen.first()
            .and_then(|r| r.toggle)
            .is_some_and(|t| t.action == Action::Resume)
    });
    assert_eq!(lock(&seen.activity).active, 0);
    close(core);
    // Killed again; the job is still paused, so ask for it.
    w.cfg.start_paused = false;
    let (core, seen) = w.open();
    wait("the row", || seen.first().is_some());
    let id = seen.first().unwrap().id;
    w.run(core.act(id, Action::Resume, false));
    wait("the end", || {
        seen.first()
            .is_some_and(|r| r.menu.first().is_some_and(|m| m.action == Action::Open))
    });
    assert_eq!(only_file(&w.host.dir), data());
    drop(core);
}

#[test]
fn a_pause_that_starts_over_asks_and_pause_all_leaves_it() {
    let w = world(false);
    let (core, seen) = w.open();
    add(&w, &core, "a.bin");
    wait("progress", || {
        seen.first()
            .is_some_and(|r| r.moving && !r.percent.is_empty())
    });
    let row = seen.first().unwrap();
    assert!(!lock(&seen.activity).only.as_ref().unwrap().can_pause);
    let r = w.run(core.act(row.id, Action::Pause, false));
    let ActResult::Ask { confirm } = r else {
        panic!("{r:?}")
    };
    assert_eq!(confirm.title, "Pause and start over?");
    let note = w.run(core.bulk(false)).unwrap();
    assert!(note.contains("keeps running"), "{note}");
    assert!(seen.first().unwrap().moving);
    assert_eq!(w.run(core.act(row.id, Action::Pause, true)), ActResult::Ok);
    wait("the pause", || {
        seen.first().is_some_and(|r| {
            r.toggle
                .as_ref()
                .is_some_and(|t| t.action == Action::Resume)
        })
    });
}

#[test]
fn a_full_phone_is_a_failure_with_a_fix() {
    let w = world(true);
    *lock(&w.host.fail) = Some("no space left".into());
    let (core, seen) = w.open();
    add(&w, &core, "a.bin");
    wait("the failure", || {
        seen.first().is_some_and(|r| r.fix.is_some())
    });
    assert!(seen.first().unwrap().label.contains("no space left"));
    *lock(&w.host.fail) = None;
    let id = seen.first().unwrap().id;
    assert_eq!(w.run(core.act(id, Action::TryAgain, false)), ActResult::Ok);
    wait("the end", || {
        seen.first()
            .is_some_and(|r| r.menu.first().is_some_and(|m| m.action == Action::Open))
    });
    assert_eq!(only_file(&w.host.dir), data());
}

#[test]
fn waiting_for_wifi_is_a_wake_plan() {
    let w = world(true);
    lock(&w.host.state).metered = Some(true);
    let (core, seen) = w.open();
    assert_eq!(
        w.run(core.change_setting("unmetered".into(), "true".into())),
        None
    );
    add(&w, &core, "a.bin");
    wait("the wait", || lock(&seen.activity).wake.unmetered);
    assert_eq!(lock(&seen.activity).active, 0);
    lock(&w.host.state).metered = Some(false);
    w.run(core.refresh_conditions());
    wait("the end", || !lock(&seen.notices).is_empty());
    assert_eq!(only_file(&w.host.dir), data());
}

#[test]
fn settings_check_what_is_typed() {
    let w = world(true);
    let (core, _seen) = w.open();
    assert_eq!(
        w.run(core.change_setting("max-jobs".into(), "0".into()))
            .as_deref(),
        Some("Enter a number from 1 to 64.")
    );
    assert_eq!(
        w.run(core.change_setting("speed".into(), "2.5".into())),
        None
    );
    w.run(core.set_folder(Some("content://tree/x".into()), "Films".into()));
    let s = w.run(core.settings());
    assert_eq!((s.folder.as_str(), s.custom_folder), ("Films", true));
    assert!(s.fields.iter().any(|f| f.id == "speed" && f.text == "2.5"));
    assert_eq!(core.new_add_sheet().now().folder, "Films");
}

// ---------------------------------------------------------------- devices

fn devices(seen: &Seen, f: impl Fn(&Devices) -> bool) -> bool {
    lock(&seen.devices).as_ref().is_some_and(f)
}

/// Two phones that know each other; the first one is the admin.
fn pair(w: &World, a: (&Core, &Seen), b: (&Core, &Seen)) {
    w.run(a.0.set_present(true, "Desk".into()));
    w.run(b.0.set_present(true, "Phone".into()));
    a.0.watch_devices(true);
    b.0.watch_devices(true);
    assert_eq!(w.run(a.0.start_pairing()), None);
    let mut code = None;
    wait("the code", || {
        devices(a.1, |d| {
            d.pairing
                .as_ref()
                .is_some_and(|p| p.code.is_some() && p.seconds_left > Some(60))
        })
    });
    if let Some(d) = lock(&a.1.devices).as_ref() {
        code = d.pairing.as_ref().and_then(|p| p.code.clone());
    }
    let code = code.unwrap();
    assert!(crate::is_pairing_code(&code));
    assert_eq!(w.run(b.0.join_devices(code)), None);
    let digits = |s: &Seen| {
        lock(&s.devices)
            .as_ref()
            .and_then(|d| d.pairing.as_ref()?.digits.clone())
    };
    wait("the digits", || {
        digits(a.1).is_some() && digits(a.1) == digits(b.1)
    });
    assert!(devices(a.1, |d| d.pairing.as_ref().unwrap().asks));
    assert!(devices(b.1, |d| !d.pairing.as_ref().unwrap().asks));
    assert_eq!(w.run(a.0.answer_pairing(true)), None);
    wait("both to be done", || {
        [a.1, b.1].iter().all(|s| {
            devices(s, |d| {
                d.linked == Some(true) && d.devices.len() == 2 && d.devices[1].online
            })
        })
    });
    w.run(a.0.stop_pairing());
    w.run(b.0.stop_pairing());
}

#[test]
fn the_devices_screen_warns_while_the_phone_would_not_help() {
    let w = world(true);
    let (core, seen) = w.open();
    w.run(core.set_present(true, "Phone".into()));
    let set = |metered, on_battery, battery_percent| {
        *lock(&w.host.state) = crate::publish::Conditions {
            metered,
            on_battery,
            battery_percent,
        };
    };
    // Nobody looks: the phone is not asked how it is.
    set(Some(true), Some(true), Some(15));
    assert!(core.devices_now().help_notes.is_empty());
    core.watch_devices(true);
    assert_eq!(
        core.devices_now().help_line,
        "Fetches parts for them over this phone's internet connection. \
         Stops below 20% battery unless charging, and on mobile data or other metered \
         connections."
    );
    let metered = "Not helping now: this connection is metered, so it could cost you money.";
    let battery = "Not helping now: battery is at 15%. It helps again when charging or at 20%.";
    assert_eq!(core.devices_now().help_notes, [metered, battery]);
    // The screen follows by itself.
    set(Some(false), Some(true), Some(15));
    wait("the warning about the battery", || {
        devices(&seen, |d| d.help_notes == [battery])
    });
    set(Some(false), Some(false), Some(15));
    wait("no warning while charging", || {
        devices(&seen, |d| d.help_notes.is_empty())
    });
    set(None, Some(false), None);
    wait("an unknown connection", || {
        devices(&seen, |d| {
            d.help_notes
                == ["Not helping now: this phone can't tell whether the connection is metered."]
        })
    });
}

#[test]
fn a_download_on_another_device_is_seen_steered_and_copied() {
    let (wa, wb) = (world(true), world(true));
    let (a, seen_a) = wa.open();
    let (b, seen_b) = wb.open();
    // Off until paired: no keys, no choice in the add sheet.
    w_present(&wb, &b);
    assert!(
        !Path::new(&wb.cfg.data_dir)
            .join("mesh-identity.json")
            .exists()
    );
    assert!(b.new_add_sheet().now().places.is_empty());
    pair(&wa, (&a, &seen_a), (&b, &seen_b));

    // From the phone: "Download on Desk", remembered.
    wait("the desk to take downloads", || {
        b.new_add_sheet()
            .now()
            .places
            .iter()
            .any(|p| p.name == "Desk" && p.available)
    });
    let sheet = b.new_add_sheet();
    let places = sheet.now().places;
    assert!(places[1].all, "all devices come second");
    // The link and the folder stay this phone's; nothing is played early.
    let f = sheet.set_place(places[1].id.clone());
    assert!(f.here && f.together && !f.offers_play_early);
    let desk = places[2].id.clone();
    let f = sheet.set_place(desk.clone());
    assert_eq!(f.place, desk);
    let f = sheet.set_link(format!("{}/film.mkv", wa.base));
    assert!(f.can_submit && !f.offers_play_early);
    let r = wb.run(sheet.submit());
    assert_eq!(
        r.note.as_deref(),
        Some("Downloading on Desk. You can follow it under Devices."),
        "{r:?}"
    );
    assert_eq!(b.new_add_sheet().now().place, desk);
    assert!(lock(&seen_b.ids).is_empty(), "not in the phone's own list");

    // It is seen, paused and resumed from the phone.
    let row = || {
        lock(&seen_b.devices)
            .as_ref()
            .and_then(|d| d.downloads.first().cloned())
    };
    wait("the download over there", || {
        row().is_some_and(|r| r.pause == Some(true) && r.fill > Some(0.0))
    });
    let (dev, key) = row().map(|r| (r.device, r.key)).unwrap();
    assert_eq!(
        wb.run(b.control_remote(dev.clone(), key.clone(), true)),
        None
    );
    wait("the pause", || {
        row().is_some_and(|r| r.pause == Some(false))
    });
    assert_eq!(
        wb.run(b.control_remote(dev.clone(), key.clone(), false)),
        None
    );
    wait("the end", || row().is_some_and(|r| r.can_copy));

    // A new name shows at once, also at what was listed before.
    assert!(row().unwrap().detail.starts_with("Desk"));
    assert_eq!(wa.run(a.rename_device(dev.clone(), "Study".into())), None);
    wait("the new name", || {
        row().is_some_and(|r| r.detail.starts_with("Study"))
    });
    assert_eq!(wa.run(a.rename_device(dev.clone(), "Desk".into())), None);
    wait("the old name", || {
        row().is_some_and(|r| r.detail.starts_with("Desk"))
    });

    // Copied: an entry of the list like any other, published, with the same bytes.
    wb.run(b.copy_here(dev, key));
    wait("the copy", || {
        seen_b
            .first()
            .is_some_and(|r| r.menu.first().is_some_and(|m| m.action == Action::Open))
    });
    assert_eq!(only_file(&wb.host.dir), data());
    assert_eq!(std::fs::read_dir(&wb.cfg.download_dir).unwrap().count(), 1);
    wait("the mark that it is copied", || {
        row().is_some_and(|r| r.copied)
    });
    b.show_details(Some(seen_b.first().unwrap().id));
    wait("the details", || {
        lock(&seen_b.details)
            .as_ref()
            .is_some_and(|d| d.subtitle == "Desk" && d.hashes.len() == 1)
    });
    assert!(lock(&seen_b.notices)[0].text.contains("saved in Downloads"));

    // Removed from the desk: the phone hears of it.
    let phone = lock(&seen_a.devices).as_ref().unwrap().devices[1]
        .id
        .clone();
    assert_eq!(wa.run(a.remove_device(phone)), None);
    wait("the phone to know", || devices(&seen_b, |d| d.removed));
    assert!(devices(&seen_b, |d| d.linked == Some(false)));
    // The desk is alone in its group: nobody is left to stay available to.
    wait("the desk to be alone", || {
        devices(&seen_a, |d| d.linked == Some(false))
    });
    assert!(b.new_add_sheet().now().places.is_empty());
    assert_eq!(wb.run(b.leave_devices()), None);
    wait("a clean start", || {
        devices(&seen_b, |d| !d.paired && !d.removed)
    });
}

#[test]
fn the_downloads_screen_follows_the_others_by_itself() {
    let (wa, wb) = (world(true), world(true));
    let (a, seen_a) = wa.open();
    let (b, seen_b) = wb.open();
    pair(&wa, (&a, &seen_a), (&b, &seen_b));
    let rows = || {
        lock(&seen_b.devices)
            .as_ref()
            .map(|d| d.downloads.clone())
            .unwrap_or_default()
    };
    let row = || rows().into_iter().next();
    // Nobody looks: nothing is kept that could grow old.
    b.watch_devices(false);
    wait("nothing listed", || rows().is_empty());
    b.watch_others(true);
    add(&wa, &a, "film.mkv");
    wait("the download over there", || {
        row().is_some_and(|r| r.unfinished && r.moving && r.fill > Some(0.0))
    });
    // The Devices screen comes and goes; the list still follows.
    b.watch_devices(true);
    b.watch_devices(false);
    let (dev, key) = row().map(|r| (r.device, r.key)).unwrap();
    assert_eq!(
        wb.run(b.control_remote(dev.clone(), key.clone(), true)),
        None
    );
    wait("the pause", || {
        row().is_some_and(|r| r.unfinished && !r.moving && r.pause == Some(false))
    });
    assert_eq!(wb.run(b.control_remote(dev, key, false)), None);
    wait("the end", || {
        row().is_some_and(|r| r.can_copy && !r.unfinished)
    });
    // Another one, and then the desk goes away: nothing of it looks as if it runs.
    add(&wa, &a, "other.mkv");
    wait("the next download", || rows().iter().any(|r| r.unfinished));
    wa.run(a.set_present(false, String::new()));
    wait("the desk to be gone", || {
        rows().iter().all(|r| !r.unfinished)
    });
    // Told by the device being offline, before its list could not be had again.
    assert!(!rows().is_empty());
    b.watch_others(false);
    wait("nothing listed", || rows().is_empty());
}

fn w_present(w: &World, c: &Core) {
    w.run(c.set_present(true, "Phone".into()));
}

#[test]
fn a_copy_goes_on_in_a_new_process() {
    // Large enough for a copy over loopback to be caught half-way.
    let (wa, wb) = (world(true), world(true));
    let (a, seen_a) = wa.open();
    let (b, seen_b) = wb.open();
    pair(&wa, (&a, &seen_a), (&b, &seen_b));
    // A finished download on the desk, made larger than what the server has.
    add(&wa, &a, "big.bin");
    wait("the desk to be done", || !lock(&seen_a.notices).is_empty());
    let file = std::fs::read_dir(&wa.host.dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let big: Vec<u8> = data().iter().copied().cycle().take(600_000_000).collect();
    std::fs::write(&file, &big).unwrap();
    let id = a.store.list_jobs().unwrap()[0].id;
    a.change_extra(id, |x| x.files[0].size = 600_000_000);
    let row = || {
        lock(&seen_b.devices)
            .as_ref()
            .and_then(|d| d.downloads.first().cloned())
    };
    wait("the finished download", || {
        row().is_some_and(|r| r.can_copy)
    });
    let r = row().unwrap();
    wb.run(b.copy_here(r.device, r.key));
    wait("some of it", || {
        let all = lock(&b.copies);
        all[0].bytes_done > 20_000_000
    });
    // Like a kill: nothing is told to stop.
    let had = lock(&b.copies)[0].bytes_done;
    assert!(had < 600_000_000);
    b.watch_devices(false);
    let m = lock(&b.mesh).take();
    wb.run(async move { m.unwrap().shutdown().await });
    close(b);
    drop(seen_b);
    let (b, seen_b) = wb.open();
    w_present(&wb, &b);
    wait("the copy to go on", || {
        let m = lock(&b.mesh).clone().unwrap();
        m.fetches().first().is_some_and(|f| f.resumed_from >= had)
    });
    // 600 MB in a debug build can take longer than one `wait`: it only has to keep moving.
    let done = || {
        seen_b
            .first()
            .is_some_and(|r| r.menu.first().is_some_and(|m| m.action == Action::Open))
    };
    loop {
        let before = lock(&b.copies)[0].bytes_done;
        if before == 600_000_000 {
            break;
        }
        wait("more of it", || {
            done() || lock(&b.copies)[0].bytes_done > before
        });
        if done() {
            break;
        }
    }
    wait("the end", done);
    assert!(only_file(&wb.host.dir) == big);
}

#[test]
fn lost_keys_are_said_and_never_replaced() {
    let (wa, wb) = (world(true), world(true));
    let (a, seen_a) = wa.open();
    let (b, seen_b) = wb.open();
    pair(&wa, (&a, &seen_a), (&b, &seen_b));
    let file = Path::new(&wb.cfg.data_dir).join("mesh-identity.json");
    let sealed = std::fs::read(&file).unwrap();
    assert!(!sealed.windows(5).any(|w| w == b"seeds"), "sealed");
    // The app starts again on a phone whose Keystore was reset.
    b.watch_devices(false);
    wb.run(b.set_present(false, String::new()));
    *lock(&wb.host.no_key) = true;
    close(b);
    let (b, seen_b2) = wb.open();
    w_present(&wb, &b);
    wait("the message", || devices(&seen_b2, |d| d.trouble.is_some()));
    assert!(wb.run(b.start_pairing()).is_some(), "no new keys");
    assert_eq!(std::fs::read(&file).unwrap(), sealed);
    // Disconnecting is the way out.
    assert_eq!(wb.run(b.leave_devices()), None);
    wait("a clean start", || {
        devices(&seen_b2, |d| d.trouble.is_none() && !d.paired)
    });
    assert!(!file.exists());
    drop(seen_b);
}

/// The app is out of sight with nothing of its own running, and the choice is "Close NDM".
fn idle() -> crate::PhoneState {
    crate::PhoneState {
        when_idle: crate::WhenIdle::Close,
        ..crate::PhoneState::default()
    }
}

#[test]
fn it_may_close_after_a_download_ended_and_not_before() {
    let w = world(true);
    let (core, seen) = w.open();
    // An app that was only opened stays.
    wait("the first look", || lock(&seen.header).is_some());
    std::thread::sleep(Duration::from_millis(600));
    assert!(!core.may_close(idle()));
    add(&w, &core, "a.bin");
    wait("progress", || lock(&seen.activity).active == 1);
    assert!(!core.may_close(idle()));
    wait("everything done", || core.may_close(idle()));
    // Only the choice to close closes.
    for when_idle in [crate::WhenIdle::Decide, crate::WhenIdle::Stay] {
        assert!(!core.may_close(crate::PhoneState {
            when_idle,
            ..idle()
        }));
    }
    // Done means: the file is where the person finds it.
    assert_eq!(only_file(&w.host.dir), data());
    assert!(!core.may_close(crate::PhoneState {
        visible: true,
        ..idle()
    }));
    w.run(core.close_down());
    assert!(!core.may_close(idle()), "once per end");
    // The same core goes on if the app is opened again.
    w.run(core.reopen());
    add(&w, &core, "b.bin");
    wait("done again", || core.may_close(idle()));
}

#[test]
fn closing_leaves_a_waiting_download_waiting() {
    let w = world(true);
    let (core, seen) = w.open();
    add(&w, &core, "done.bin");
    wait("the end", || !lock(&seen.notices).is_empty());
    lock(&w.host.state).metered = Some(true);
    w.run(core.refresh_conditions());
    w.run(core.change_setting("unmetered".into(), "true".into()));
    add(&w, &core, "later.bin");
    wait("the wait", || lock(&seen.activity).wake.unmetered);
    wait("it may close", || core.may_close(idle()));
    w.run(core.close_down());
    std::thread::sleep(Duration::from_millis(600));
    assert!(lock(&seen.activity).wake.unmetered);
    close(core);
    // The next process, woken by the system, finishes it.
    lock(&w.host.state).metered = Some(false);
    let (core, seen) = w.open();
    w.run(core.refresh_conditions());
    wait("the end", || !lock(&seen.notices).is_empty());
}

/// A site with a page of files; `/in/` gives a file only to who is logged in.
fn site(w: &World) -> String {
    let l = w
        .server
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let html = |s: &'static str| axum::response::Html(s);
    let app = axum::Router::new()
        .route(
            "/get",
            axum::routing::get(move || async move {
                html(
                    "<title>Our files</title><a href='/f/a.zip'>a</a> <a href='f/b.pdf'>b</a>
                     <img src='/logo.png'><a href='/about'>About</a>",
                )
            }),
        )
        .route(
            "/nothing",
            axum::routing::get(move || async move { html("<p>Hello") }),
        )
        .route(
            "/v/{name}",
            axum::routing::get(|axum::extract::Path(name): axum::extract::Path<String>| async move {
                let list = |tags: &str, end: &str| {
                    format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n{tags}#EXTINF:2,\na.ts\n#EXTINF:2,\nb.ts\n{end}")
                        .into_bytes()
                };
                let mut piece = vec![0xff_u8; 188 * 4];
                piece.iter_mut().step_by(188).for_each(|b| *b = 0x47);
                match name.as_str() {
                    "master.m3u8" => b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=1280x720\nhigh.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=640x360\nlow.m3u8\n".to_vec(),
                    "live.m3u8" => list("", ""),
                    "locked.m3u8" => list("#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n", "#EXT-X-ENDLIST\n"),
                    // Its second half takes a while.
                    "slow.m3u8" => b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n#EXTINF:2,\nlate.ts\n#EXT-X-ENDLIST\n".to_vec(),
                    "late.ts" => {
                        tokio::time::sleep(Duration::from_secs(4)).await;
                        piece
                    }
                    n if n.ends_with(".m3u8") => list("", "#EXT-X-ENDLIST\n"),
                    _ => piece,
                }
            }),
        )
        .route("/f/{name}", axum::routing::get(|| async { "file" }))
        .route(
            "/in/{name}",
            axum::routing::get(|h: HeaderMap| async move {
                let login = h.get("cookie").and_then(|v| v.to_str().ok());
                if login == Some("id=7") {
                    Ok("secret file")
                } else {
                    Err(StatusCode::FORBIDDEN)
                }
            }),
        );
    w.server
        .spawn(async move { axum::serve(l, app).await.unwrap() });
    base
}

fn names(f: &AddForm) -> Vec<String> {
    let FileList::Ready { pick, .. } = &f.files else {
        return vec![];
    };
    let name = |r: &PickLine| match r {
        PickLine::File { name, .. } => Some(name.clone()),
        PickLine::Folder { .. } => None,
    };
    pick.rows.iter().filter_map(name).collect()
}

#[test]
fn a_page_becomes_one_download_for_each_ticked_file() {
    let w = world(true);
    let base = site(&w);
    let (core, _seen) = w.open();
    let sheet = core.new_add_sheet();
    assert_eq!(sheet.set_link(format!("{base}/get")).page, PageState::Ask);
    let f = sheet.begin_look();
    assert!(
        f.page == PageState::Looking { video: false } && !f.can_submit,
        "{f:?}"
    );
    let f = w.run(sheet.look());
    assert_eq!(f.page, PageState::Listed { pictures: 1 });
    let mut found = names(&f);
    found.sort();
    assert_eq!(found, ["a.zip", "b.pdf"]);
    assert!(!f.can_submit, "nothing is ticked for the person");
    assert!(names(&sheet.show_pictures()).contains(&"logo.png".to_owned()));
    sheet.pick(PickOp::File {
        index: 0,
        range: false,
    });
    let f = sheet.pick(PickOp::File {
        index: 1,
        range: false,
    });
    assert!(f.can_submit, "{f:?}");
    let r = w.run(sheet.submit());
    assert!(r.added, "{r:?}");
    assert_eq!(r.note.as_deref(), Some("Added 2 downloads"));
    let public = w.host.dir.clone();
    wait("both files", || has_finished(&public, 2));
}

#[test]
fn a_page_without_files_says_so_and_another_link_forgets_it() {
    let w = world(true);
    let base = site(&w);
    let (core, _seen) = w.open();
    let sheet = core.new_add_sheet();
    sheet.set_link(format!("{base}/nothing"));
    assert_eq!(w.run(sheet.look()).page, PageState::Empty);
    let f = sheet.set_link(format!("{base}/f/a.zip"));
    assert!(f.page == PageState::None && f.can_submit, "{f:?}");
    // A link without a name that turns out to be a file.
    sheet.set_link(format!("{base}/f/latest"));
    let f = w.run(sheet.look());
    assert!(f.page == PageState::None && f.can_submit, "{f:?}");
    // Handed over as a file: not asked for before it is downloaded.
    sheet.set_link(format!("{base}/get"));
    assert_eq!(sheet.is_file().page, PageState::None);
    sheet.set_link("http://127.0.0.1:1/x".into());
    assert!(matches!(w.run(sheet.look()).page, PageState::Failed { .. }));
}

#[test]
fn a_caught_download_brings_its_login() {
    let w = world(true);
    let base = site(&w);
    let (core, _seen) = w.open();
    let sheet = core.new_add_sheet();
    let f = sheet.set_caught(
        format!("{base}/in/mine.zip"),
        Some("id=7".into()),
        Some("UA".into()),
        Some(format!("{base}/get")),
    );
    assert!(f.can_submit && f.page == PageState::None, "{f:?}");
    assert!(w.run(sheet.submit()).added);
    let public = w.host.dir.clone();
    wait("the file", || has_finished(&public, 1));
    assert_eq!(only_file(&public), b"secret file");
    // What a page view shows, with the login of the page.
    let sheet = core.new_add_sheet();
    let f = w.run(sheet.read_page(
        format!("{base}/get"),
        "<a href='/in/other.zip'>x</a>".into(),
        Some("id=7".into()),
        "UA".into(),
    ));
    assert_eq!(names(&f), ["other.zip"]);
    assert!(f.can_submit, "the only file is ticked: {f:?}");
    assert!(w.run(sheet.submit()).added);
    wait("the other file", || has_finished(&public, 2));
}

#[test]
fn a_video_in_pieces_offers_its_qualities_and_becomes_one_file() {
    let w = world(true);
    let base = site(&w);
    let (core, _seen) = w.open();
    let sheet = core.new_add_sheet();
    let f = sheet.set_stream(
        format!("{base}/v/master.m3u8"),
        "My holiday: day 1/2".into(),
        None,
        Some("UA".into()),
        Some(format!("{base}/get")),
    );
    assert!(
        f.page == PageState::Looking { video: true } && !f.can_submit,
        "{f:?}"
    );
    let f = w.run(sheet.look());
    let PageState::Video {
        length, qualities, ..
    } = &f.page
    else {
        panic!("{f:?}")
    };
    let labels: Vec<_> = qualities
        .iter()
        .map(|q| (q.label.as_str(), q.chosen))
        .collect();
    assert_eq!(
        (length.as_str(), labels),
        ("0:04", vec![("720p", true), ("360p", false)])
    );
    let f = sheet.choose_quality(1);
    assert!(f.can_submit, "{f:?}");
    assert!(w.run(sheet.submit()).added);
    let public = w.host.dir.clone();
    wait("the video", || has_finished(&public, 1));
    assert_eq!(only_file(&public).len(), 188 * 8);
    let name = std::fs::read_dir(&public)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    let name = name.to_string_lossy().into_owned();
    assert!(
        name.contains("My holiday") && name.ends_with("2.ts"),
        "{name}"
    );
}

/// Its size is not known until the end: the bar follows the playing time that is there.
#[test]
fn the_bar_of_a_video_on_another_device_moves() {
    let (wa, wb) = (world(true), world(true));
    let base = site(&wa);
    let (a, seen_a) = wa.open();
    let (b, seen_b) = wb.open();
    pair(&wa, (&a, &seen_a), (&b, &seen_b));
    b.watch_others(true);
    wait("the desk to take downloads", || {
        b.new_add_sheet()
            .now()
            .places
            .iter()
            .any(|p| p.name == "Desk" && p.available)
    });
    let sheet = b.new_add_sheet();
    sheet.set_stream(
        format!("{base}/v/slow.m3u8"),
        "Film".into(),
        None,
        None,
        None,
    );
    wb.run(sheet.look());
    let places = sheet.now().places;
    let desk = places.iter().find(|p| p.name == "Desk").unwrap();
    assert!(sheet.set_place(desk.id.clone()).can_submit);
    wb.run(sheet.submit());
    wait("half of the video", || {
        lock(&seen_b.devices).as_ref().is_some_and(|d| {
            d.downloads
                .first()
                .is_some_and(|r| r.percent == "50%" && r.fill == Some(0.5))
        })
    });
}

#[test]
fn a_video_that_cannot_be_taken_says_why() {
    let w = world(true);
    let base = site(&w);
    let (core, _seen) = w.open();
    let sheet = core.new_add_sheet();
    for (link, word) in [
        (format!("{base}/v/live.m3u8"), "live"),
        (format!("{base}/v/locked.m3u8"), "protected"),
        (
            "https://manifest.googlevideo.com/a.m3u8".into(),
            "does not allow",
        ),
    ] {
        assert_eq!(sheet.set_link(link).page, PageState::Ask);
        let f = w.run(sheet.look());
        let PageState::NoVideo { reason } = &f.page else {
            panic!("{f:?}")
        };
        assert!(reason.contains(word) && !f.can_submit, "{f:?}");
    }
    let f = sheet.set_link(format!("{base}/f/a.zip"));
    assert!(f.can_submit && f.page == PageState::None, "{f:?}");
}

#[test]
fn other_devices_are_let_help_and_let_go_from_the_menu() {
    let (wa, wb) = (world(true), world(true));
    let (a, seen_a) = wa.open();
    let (b, seen_b) = wb.open();
    let switch = |menu: &[ActionItem]| -> Vec<(Action, String)> {
        menu.iter()
            .filter(|m| matches!(m.action, Action::UseAllDevices | Action::OnlyThisDevice))
            .map(|m| (m.action, m.label.clone()))
            .collect()
    };
    let row = || seen_a.first().map(|r| switch(&r.menu)).unwrap_or_default();
    let details = || {
        lock(&seen_a.details)
            .as_ref()
            .map(|d| {
                let said = d.facts.iter().find(|f| f.label == "Devices");
                (switch(&d.menu), said.map(|f| f.value.clone()))
            })
            .unwrap_or_default()
    };
    let all = vec![(Action::UseAllDevices, "Use all my devices".to_owned())];
    let only = vec![(Action::OnlyThisDevice, "Only this device".to_owned())];

    // Slow enough to stay in the middle of it.
    wa.pace.store(2000, Ordering::Relaxed);
    add(&wa, &a, "film.mkv");
    wait("some of it", || {
        seen_a
            .first()
            .is_some_and(|r| r.moving && !r.percent.is_empty())
    });
    let id = seen_a.first().unwrap().id;
    let key = seen_a.first().unwrap().key;
    a.show_details(Some(id));
    wait("the details", || lock(&seen_a.details).is_some());
    assert!(row().is_empty(), "there is nobody else to ask");

    // The menu follows as soon as another device is paired.
    pair(&wa, (&a, &seen_a), (&b, &seen_b));
    wait("the choice", || row() == all);
    wait("in the details too", || {
        details() == (all.clone(), Some("Only this device".into()))
    });

    let stored = || {
        let id = key.parse().unwrap();
        a.svc().get(id).unwrap().request.policy.together
    };
    // While it runs.
    assert_eq!(
        wa.run(a.act(id, Action::UseAllDevices, false)),
        ActResult::Ok
    );
    assert_eq!(stored(), Some(Default::default()));
    wait("on", || row() == only);
    wait("on in the details", || {
        details() == (only.clone(), Some("All my devices".into()))
    });
    assert_eq!(
        wa.run(a.act(id, Action::OnlyThisDevice, false)),
        ActResult::Ok
    );
    assert_eq!(stored(), None);
    wait("off", || row() == all);

    // And while it is paused.
    assert_eq!(wa.run(a.act(id, Action::Pause, false)), ActResult::Ok);
    wait("the pause", || seen_a.first().is_some_and(|r| !r.moving));
    assert_eq!(row(), all);
    assert_eq!(
        wa.run(a.act(id, Action::UseAllDevices, false)),
        ActResult::Ok
    );
    assert_eq!(stored(), Some(Default::default()));
    wait("on while paused", || row() == only);
    assert!(seen_a.first().is_some_and(|r| !r.moving), "still paused");
    assert_eq!(
        wa.run(a.act(id, Action::OnlyThisDevice, false)),
        ActResult::Ok
    );
    wait("off while paused", || row() == all);
    close(b);
    close(a);
}
