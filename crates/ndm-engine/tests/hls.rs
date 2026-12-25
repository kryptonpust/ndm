//! Videos in pieces (HLS and DASH), against a small site on this machine.
#![allow(missing_docs)]

mod common;

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Response, Uri, header};
use common::{Harness, pattern, sha256_hex, test_config};
use ndm_engine::{Engine, EngineConfig, JobOutcome, Progress};
use ndm_hls::synth::{Addressing, fragment, init, read_fragments, read_tracks, sidx};
use ndm_types::{
    Cookies, ErrorClass, HlsProblem, JobError, JobId, JobRequest, JobState, Receipt, Source,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
struct Seen {
    /// Path and query.
    uri: String,
    headers: HeaderMap,
}

#[derive(Default)]
struct Pages {
    files: HashMap<String, Vec<u8>>,
    /// Bodies served once each, before what `files` has.
    first: HashMap<String, VecDeque<Vec<u8>>>,
    /// Statuses by path and query.
    status: HashMap<String, u16>,
    /// The same, used up one at a time.
    failures: HashMap<String, u32>,
    redirects: HashMap<String, String>,
    /// Requests for these paths wait until opened.
    gates: HashMap<String, watch::Receiver<bool>>,
}

#[derive(Default)]
struct Site {
    pages: Mutex<Pages>,
    log: Mutex<Vec<Seen>>,
}

impl Site {
    async fn start() -> (Arc<Site>, SocketAddr) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let site = Arc::new(Site::default());
        let app = Router::new().fallback(serve).with_state(Arc::clone(&site));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (site, addr)
    }

    fn pages(&self) -> std::sync::MutexGuard<'_, Pages> {
        self.pages.lock().expect("pages")
    }

    fn put(&self, path: &str, body: impl Into<Vec<u8>>) {
        self.pages().files.insert(path.into(), body.into());
    }

    fn gate(&self, path: &str) -> watch::Sender<bool> {
        let (tx, rx) = watch::channel(false);
        self.pages().gates.insert(path.into(), rx);
        tx
    }

    fn requests(&self, path: &str) -> usize {
        let log = self.log.lock().expect("log");
        log.iter()
            .filter(|s| s.uri.split('?').next() == Some(path))
            .count()
    }

    fn log(&self) -> Vec<Seen> {
        self.log.lock().expect("log").clone()
    }
}

async fn serve(State(site): State<Arc<Site>>, uri: Uri, headers: HeaderMap) -> Response<Body> {
    let full = uri
        .path_and_query()
        .map_or_else(String::new, ToString::to_string);
    let path = uri.path().to_owned();
    site.log.lock().expect("log").push(Seen {
        uri: full.clone(),
        headers: headers.clone(),
    });
    let gate = site.pages().gates.get(&path).cloned();
    if let Some(mut gate) = gate {
        let _ = gate.wait_for(|open| *open).await;
    }
    let reply = |status: u16| Response::builder().status(status);
    let body = {
        let mut p = site.pages();
        if let Some(left) = p.failures.get_mut(&full)
            && *left > 0
        {
            *left -= 1;
            return reply(503).body(Body::empty()).expect("response");
        }
        if let Some(&status) = p.status.get(&full) {
            return reply(status).body(Body::empty()).expect("response");
        }
        if let Some(to) = p.redirects.get(&path) {
            return reply(302)
                .header(header::LOCATION, to)
                .body(Body::empty())
                .expect("response");
        }
        match p.first.get_mut(&path).and_then(VecDeque::pop_front) {
            Some(b) => Some(b),
            None => p.files.get(&path).cloned(),
        }
    };
    let Some(body) = body else {
        return reply(404).body(Body::empty()).expect("response");
    };
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)));
    match range {
        Some((a, b)) if a <= b && a < body.len() => {
            let b = b.min(body.len() - 1);
            reply(206)
                .header(
                    header::CONTENT_RANGE,
                    format!("bytes {a}-{b}/{}", body.len()),
                )
                .body(Body::from(body[a..=b].to_vec()))
                .expect("response")
        }
        _ => reply(200).body(Body::from(body)).expect("response"),
    }
}

/// A media playlist of two-second pieces; `tags` go before the pieces.
fn playlist(tags: &str, pieces: &[String]) -> String {
    let mut out = format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n{tags}");
    for p in pieces {
        out.push_str(&format!("#EXTINF:2.0,\n{p}\n"));
    }
    out.push_str("#EXT-X-ENDLIST\n");
    out
}

/// A transport stream video at `dir/index.m3u8`; returns the whole of it.
fn ts_video(site: &Site, dir: &str, count: usize, seed: u64) -> Vec<u8> {
    let names: Vec<_> = (0..count).map(|n| format!("s{n}.ts")).collect();
    let mut all = Vec::new();
    for (n, name) in names.iter().enumerate() {
        let mut data = pattern(20_000 + n * 1000, seed + n as u64);
        data[0] = 0x47;
        all.extend_from_slice(&data);
        site.put(&format!("{dir}/{name}"), data);
    }
    site.put(&format!("{dir}/index.m3u8"), playlist("", &names));
    all
}

fn sample(side: &str, n: usize) -> Vec<u8> {
    format!("<{side} {n}>").repeat(500).into_bytes()
}

/// Picture and sound apart, in MP4 pieces, at `/film/master.m3u8`.
fn mp4_video(site: &Site, count: usize) {
    site.put(
        "/film/master.m3u8",
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"en\",DEFAULT=YES,URI=\"a/index.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,AUDIO=\"a\"\n\
         v/index.m3u8\n",
    );
    for (side, handler, entry) in [("v", b"vide", b"avc1"), ("a", b"soun", b"mp4a")] {
        site.put(
            &format!("/film/{side}/init.mp4"),
            init(1, handler, 1000, entry),
        );
        let names: Vec<_> = (0..count).map(|n| format!("s{n}.m4s")).collect();
        for (n, name) in names.iter().enumerate() {
            let piece = fragment(1, n as u32, &[&sample(side, n)], Addressing::Moof);
            site.put(&format!("/film/{side}/{name}"), piece);
        }
        site.put(
            &format!("/film/{side}/index.m3u8"),
            playlist("#EXT-X-MAP:URI=\"init.mp4\"\n", &names),
        );
    }
}

/// The DASH manifest for the files of [`mp4_video`], at `/film/manifest.mpd`.
fn dash_manifest(site: &Site, count: usize, inside: &str) {
    let set = |id: &str, mime: &str, extra: &str| {
        format!(
            "<AdaptationSet mimeType=\"{mime}\"><Representation id=\"{id}\" {extra}/>\
             </AdaptationSet>"
        )
    };
    let manifest = format!(
        "<MPD type=\"static\" mediaPresentationDuration=\"PT{}S\"><Period>{inside}\
         <SegmentTemplate duration=\"2\" startNumber=\"0\" \
         initialization=\"$RepresentationID$/init.mp4\" \
         media=\"$RepresentationID$/s$Number$.m4s\"/>{}{}</Period></MPD>",
        2 * count,
        set("v", "video/mp4", "bandwidth=\"800000\" height=\"360\""),
        set("a", "audio/mp4", "bandwidth=\"100000\""),
    );
    site.put("/film/manifest.mpd", manifest);
}

/// What the joined file of [`mp4_video`] must hold.
fn expected_fragments(count: usize) -> Vec<(u32, u32, Vec<u8>)> {
    (0..count)
        .flat_map(|n| {
            let seq = 2 * n as u32 + 1;
            [(seq, 1, sample("v", n)), (seq + 1, 2, sample("a", n))]
        })
        .collect()
}

fn job(url: &str, h: &Harness, height: Option<u32>) -> JobRequest {
    let source = Source::hls(url, height).expect("source");
    let mut r = JobRequest::to_dir(source, h.out());
    r.policy.connections = 3;
    r.policy.hash = Some(true);
    r.policy.max_retries = 3;
    r
}

fn done(outcome: JobOutcome) -> Receipt {
    match outcome {
        JobOutcome::Done(r) => r,
        other => panic!("expected Done, got {other:?}"),
    }
}

fn failed(outcome: JobOutcome) -> JobError {
    match outcome {
        JobOutcome::Failed(e) => e,
        other => panic!("expected Failed, got {other:?}"),
    }
}

fn read(r: &Receipt) -> Vec<u8> {
    std::fs::read(&r.path).expect("read")
}

#[tokio::test(flavor = "multi_thread")]
async fn transport_stream_of_the_chosen_quality() {
    let (site, addr) = Site::start().await;
    let small = ts_video(&site, "/clips/My%20Clip/360", 5, 100);
    let large = ts_video(&site, "/clips/My%20Clip/720", 5, 200);
    site.put(
        "/clips/My%20Clip/master.m3u8",
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=1280x720\n720/index.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=640x360\n360/index.m3u8\n",
    );
    let h = Harness::new(test_config());
    let url = format!("http://{addr}/clips/My%20Clip/master.m3u8");

    let r = done(h.download(&job(&url, &h, Some(480))).await);
    assert!(read(&r) == small);
    assert_eq!(r.size, small.len() as u64);
    assert_eq!(r.sha256, sha256_hex(&small));
    assert_eq!(r.path, h.out().join("My Clip.ts"));
    assert!(r.bytes_downloaded > r.size, "playlists count too");

    let r = done(h.download(&job(&url, &h, None)).await);
    assert!(read(&r) == large);
    assert_eq!(r.path, h.out().join("My Clip (1).ts"));
}

#[tokio::test(flavor = "multi_thread")]
async fn mp4_with_an_initialisation_section() {
    let (site, addr) = Site::start().await;
    let head = init(1, b"vide", 1000, b"avc1");
    site.put("/a/trailer.mp4", head.clone());
    let names: Vec<_> = (0..3).map(|n| format!("p{n}.m4s")).collect();
    for (n, name) in names.iter().enumerate() {
        let piece = fragment(1, 0, &[&sample("v", n)], Addressing::Moof);
        site.put(&format!("/a/{name}"), piece);
    }
    site.put(
        "/a/trailer.m3u8",
        playlist("#EXT-X-MAP:URI=\"trailer.mp4\"\n", &names),
    );
    let h = Harness::new(test_config());
    let r = done(
        h.download(&job(&format!("http://{addr}/a/trailer.m3u8"), &h, None))
            .await,
    );
    let file = read(&r);
    assert_eq!(r.path, h.out().join("trailer.mp4"));
    assert!(file.starts_with(&head));
    let expected: Vec<_> = (0..3).map(|n| (n as u32 + 1, 1, sample("v", n))).collect();
    assert_eq!(read_fragments(&file), expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn separate_sound_goes_into_the_same_file() {
    let (site, addr) = Site::start().await;
    mp4_video(&site, 4);
    let h = Harness::new(test_config());
    let r = done(
        h.download(&job(&format!("http://{addr}/film/master.m3u8"), &h, None))
            .await,
    );
    let file = read(&r);
    assert_eq!(r.path, h.out().join("film.mp4"));
    assert_eq!(
        read_tracks(&file),
        [(b"vide".to_vec(), 1), (b"soun".to_vec(), 2)]
    );
    assert_eq!(read_fragments(&file), expected_fragments(4));
}

#[tokio::test(flavor = "multi_thread")]
async fn pieces_that_are_parts_of_one_file() {
    let (site, addr) = Site::start().await;
    let mut data = pattern(30_000, 7);
    for at in [0, 10_000, 15_000] {
        data[at] = 0x47;
    }
    site.put("/r/all.ts", data.clone());
    site.put(
        "/r/index.m3u8",
        "#EXTM3U\n#EXTINF:2,\n#EXT-X-BYTERANGE:10000@0\nall.ts\n#EXTINF:2,\n\
         #EXT-X-BYTERANGE:5000\nall.ts\n#EXTINF:2,\n#EXT-X-BYTERANGE:15000\nall.ts\n\
         #EXT-X-ENDLIST\n",
    );
    let h = Harness::new(test_config());
    let r = done(
        h.download(&job(&format!("http://{addr}/r/index.m3u8"), &h, None))
            .await,
    );
    assert!(read(&r) == data);
    let ranges: Vec<_> = site
        .log()
        .iter()
        .filter_map(|s| s.headers.get(header::RANGE))
        .map(|v| v.to_str().expect("range").to_owned())
        .collect();
    assert_eq!(ranges.len(), 3);
    assert!(ranges.contains(&"bytes=10000-14999".to_owned()));
}

/// Pieces written according to the job's journal.
fn written(h: &Harness, id: JobId) -> usize {
    h.store
        .load_hash_checkpoint(id)
        .expect("journal")
        .and_then(|(_, b)| {
            let text = String::from_utf8(b).ok()?;
            text.split(' ').nth(1)?.parse().ok()
        })
        .unwrap_or(0)
}

/// Run `id` on `engine` until `pieces` are written, then pause it (or kill it).
async fn stop_after(h: &Harness, id: JobId, pieces: usize, kill: bool) {
    let (tx, rx) = watch::channel(Progress::default());
    let cancel = CancellationToken::new();
    let (engine, stop) = (h.engine.clone(), cancel.clone());
    let task = tokio::spawn(async move { engine.run_job(id, stop, tx).await });
    tokio::time::timeout(Duration::from_secs(20), async {
        while written(h, id) < pieces {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("no progress");
    {
        let p = rx.borrow();
        assert_eq!(p.total, None);
        // One part, measured against the likely size: half way by time, or near it.
        let part = p.parts.first().expect("part");
        assert!(part.done <= part.end && part.done > 0, "{part:?}");
    }
    if kill {
        task.abort();
        let _ = task.await;
    } else {
        cancel.cancel();
        let outcome = task.await.expect("task").expect("engine");
        assert_eq!(outcome, JobOutcome::Paused);
        assert_eq!(h.store.get_job(id).expect("job").state, JobState::Paused);
    }
}

async fn stop_and_go_on(manifest: &str, kill: bool) {
    let (site, addr) = Site::start().await;
    mp4_video(&site, 6);
    dash_manifest(&site, 6, "");
    let gate = site.gate("/film/v/s3.m4s");
    let h = Harness::new(test_config());
    let url = format!("http://{addr}/film/{manifest}");
    let id = h
        .engine
        .submit(&job(&url, &h, None), false)
        .expect("submit")
        .id;
    // v0 a0 v1 a1 v2 a2, then v3 hangs.
    stop_after(&h, id, 6, kill).await;
    let part = h
        .store
        .get_job(id)
        .expect("job")
        .resolved
        .expect("resolved")
        .part_path;
    // What a crash may leave behind the last whole piece.
    let mut bytes = std::fs::read(&part).expect("part");
    bytes.extend_from_slice(b"half a piece that was never noted");
    std::fs::write(&part, bytes).expect("part");
    gate.send(true).expect("gate");

    let engine = Engine::new(test_config(), h.store.clone()).expect("engine");
    let (tx, _rx) = watch::channel(Progress::default());
    let r = done(
        engine
            .run_job(id, CancellationToken::new(), tx)
            .await
            .expect("engine"),
    );
    let file = read(&r);
    assert_eq!(read_fragments(&file), expected_fragments(6));
    assert_eq!(r.restarts, 0);
    for n in 0..3 {
        for side in ["v", "a"] {
            let path = format!("/film/{side}/s{n}.m4s");
            assert_eq!(site.requests(&path), 1, "{path} was fetched again");
        }
    }
    // Byte for byte what one run makes.
    let again = Harness::new(test_config());
    let whole = done(again.download(&job(&url, &again, None)).await);
    assert!(read(&whole) == file);
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_and_resume() {
    stop_and_go_on("master.m3u8", false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_after_a_crash() {
    stop_and_go_on("master.m3u8", true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_video_starts_over() {
    let (site, addr) = Site::start().await;
    ts_video(&site, "/v/one", 6, 1);
    let gate = site.gate("/v/one/s3.ts");
    let h = Harness::new(test_config());
    let url = format!("http://{addr}/v/one/index.m3u8");
    let id = h
        .engine
        .submit(&job(&url, &h, None), false)
        .expect("submit")
        .id;
    stop_after(&h, id, 3, false).await;
    gate.send(true).expect("gate");
    // Another cut of it, a piece longer.
    let new = ts_video(&site, "/v/one", 7, 50);

    let r = done(h.run(id).await);
    assert!(read(&r) == new);
    assert_eq!(r.restarts, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_piece_addresses_are_read_again() {
    let (site, addr) = Site::start().await;
    let whole = ts_video(&site, "/x", 5, 9);
    let signed = |sig: &str| {
        let names: Vec<_> = (0..5).map(|n| format!("s{n}.ts?sig={sig}")).collect();
        playlist("", &names).into_bytes()
    };
    site.put("/x/index.m3u8", signed("new"));
    site.pages()
        .first
        .entry("/x/index.m3u8".into())
        .or_default()
        .push_back(signed("old"));
    site.pages().status.insert("/x/s2.ts?sig=old".into(), 403);
    let h = Harness::new(test_config());
    let mut req = job(&format!("http://{addr}/x/index.m3u8"), &h, None);
    req.policy.connections = 1;
    let r = done(h.download(&req).await);
    assert!(read(&r) == whole);
    assert_eq!(site.requests("/x/index.m3u8"), 2);
    assert_eq!(site.requests("/x/s0.ts"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_piece_that_stays_gone_fails_without_leaking_its_query() {
    let (site, addr) = Site::start().await;
    ts_video(&site, "/g", 4, 9);
    let names: Vec<_> = (0..4).map(|n| format!("s{n}.ts?token=SECRET")).collect();
    site.put("/g/index.m3u8", playlist("", &names));
    site.pages()
        .status
        .insert("/g/s2.ts?token=SECRET".into(), 404);
    let h = Harness::new(test_config());
    let url = format!("http://{addr}/g/index.m3u8");
    let e = failed(h.download(&job(&url, &h, None)).await);
    assert_eq!(e.class, ErrorClass::Permanent);
    assert!(e.message.contains("404"), "{e}");
    assert!(!e.message.contains("SECRET"), "{e}");
    assert_eq!(site.requests("/g/index.m3u8"), 2, "read anew once");
    assert_eq!(std::fs::read_dir(h.out()).expect("out").count(), 0);

    // A connection that never works.
    let gone = "#EXTM3U\n#EXTINF:2,\nhttp://127.0.0.1:1/s.ts?token=SECRET\n#EXT-X-ENDLIST\n";
    site.put("/g/dead.m3u8", gone);
    let url = format!("http://{addr}/g/dead.m3u8");
    let e = failed(h.download(&job(&url, &h, None)).await);
    assert_eq!(e.class, ErrorClass::Transient);
    assert!(!e.message.contains("SECRET"), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_busy_server_is_asked_again() {
    let (site, addr) = Site::start().await;
    let whole = ts_video(&site, "/b", 4, 3);
    site.pages().failures.insert("/b/s1.ts".into(), 2);
    let h = Harness::new(test_config());
    let url = format!("http://{addr}/b/index.m3u8");
    assert!(read(&done(h.download(&job(&url, &h, None)).await)) == whole);
    assert_eq!(site.requests("/b/s1.ts"), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn encrypted_and_live_videos_are_refused() {
    let (site, addr) = Site::start().await;
    let pieces = vec!["s0.ts".to_string()];
    site.put(
        "/e/index.m3u8",
        playlist("#EXT-X-KEY:METHOD=AES-128,URI=\"secret.key\"\n", &pieces),
    );
    site.put("/l/index.m3u8", "#EXTM3U\n#EXTINF:2,\ns0.ts\n");
    site.put("/n/index.m3u8", "<!doctype html><title>Sign in</title>");
    let h = Harness::new(test_config());
    for (dir, words) in [
        ("e", "encrypted"),
        ("l", "live"),
        ("n", "not a video playlist"),
    ] {
        let url = format!("http://{addr}/{dir}/index.m3u8");
        let e = failed(h.download(&job(&url, &h, None)).await);
        assert_eq!(e.class, ErrorClass::Permanent);
        assert!(e.message.contains(words), "{e}");
    }
    let asked: Vec<_> = site.log().iter().map(|s| s.uri.clone()).collect();
    assert_eq!(
        asked,
        ["/e/index.m3u8", "/l/index.m3u8", "/n/index.m3u8"],
        "neither the key nor a piece"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn separate_sound_in_a_transport_stream_is_refused() {
    let (site, addr) = Site::start().await;
    ts_video(&site, "/t/v", 2, 1);
    ts_video(&site, "/t/a", 2, 2);
    site.put(
        "/t/master.m3u8",
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"en\",URI=\"a/index.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"a\"\nv/index.m3u8\n",
    );
    let h = Harness::new(test_config());
    let url = format!("http://{addr}/t/master.m3u8");
    let e = failed(h.download(&job(&url, &h, None)).await);
    assert!(e.message.contains("sound"), "{e}");
    assert_eq!(site.requests("/t/v/s0.ts"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn logins_stay_with_the_playlists_origin() {
    let (site, addr) = Site::start().await;
    let (other, elsewhere) = Site::start().await;
    let mut data = pattern(1000, 1);
    data[0] = 0x47;
    site.put("/c/near.ts", data.clone());
    other.put("/far.ts", data.clone());
    // Another host and another port: neither cookie nor header belongs there.
    let far = format!("http://localhost:{}/far.ts", elsewhere.port());
    site.put("/c/index.m3u8", playlist("", &["near.ts".to_string(), far]));
    let h = Harness::new(test_config());
    let mut req = job(&format!("http://{addr}/c/index.m3u8"), &h, None);
    req.cookies = Cookies::from_header("session=abc");
    req.headers = vec![
        ("Authorization".into(), "Bearer t0ken".into()),
        ("Referer".into(), "http://page.example/".into()),
    ];
    done(h.download(&req).await);
    for s in site.log() {
        assert_eq!(s.headers["cookie"], "session=abc", "{}", s.uri);
        assert_eq!(s.headers["authorization"], "Bearer t0ken", "{}", s.uri);
    }
    let far = other.log();
    assert_eq!(far.len(), 1);
    assert!(!far[0].headers.contains_key("cookie"));
    assert!(!far[0].headers.contains_key("authorization"));
    assert_eq!(far[0].headers["referer"], "http://page.example/");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_public_site_cannot_point_at_this_network() {
    let (site, addr) = Site::start().await;
    let port = addr.port();
    // A name that is not local, served by the test server.
    let h = Harness::new(EngineConfig {
        debug_resolve: vec![("video.example.test".into(), addr)],
        ..test_config()
    });
    let public = format!("http://video.example.test:{port}");
    let whole = ts_video(&site, "/ok", 2, 1);
    let url = format!("{public}/ok/index.m3u8");
    assert!(read(&done(h.download(&job(&url, &h, None)).await)) == whole);

    let named = [
        format!("http://127.0.0.1:{port}/inside"),
        format!("http://localhost:{port}/inside"),
        format!("http://[::1]:{port}/inside"),
        format!("http://[::ffff:127.0.0.1]:{port}/inside"),
        "http://192.168.1.1/inside".to_string(),
        // Public address, redirected inside.
        format!("{public}/moved"),
    ];
    site.pages()
        .redirects
        .insert("/moved".into(), format!("http://127.0.0.1:{port}/inside"));
    for target in named {
        for master in [false, true] {
            let body = if master {
                format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n{target}\n")
            } else {
                playlist("", std::slice::from_ref(&target))
            };
            site.put("/bad/index.m3u8", body);
            let url = format!("{public}/bad/index.m3u8");
            let mut req = job(&url, &h, None);
            req.client_key = Some(format!("{target} {master}"));
            let e = failed(h.download(&req).await);
            assert!(e.message.contains("refusing an address"), "{target}: {e}");
        }
    }
    assert_eq!(site.requests("/inside"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn pieces_waiting_to_be_written_are_limited() {
    let (site, addr) = Site::start().await;
    let whole = ts_video(&site, "/b", 6, 1);
    let first = site.gate("/b/s0.ts");
    // No room for more than the piece that is to be written next.
    let h = Harness::new(EngineConfig {
        hls_buffer_bytes: 1,
        ..test_config()
    });
    let req = job(&format!("http://{addr}/b/index.m3u8"), &h, None);
    let later = || (1..6).map(|n| site.requests(&format!("/b/s{n}.ts"))).sum();
    let watch = async {
        while site.requests("/b/s0.ts") == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let early: usize = later();
        first.send(true).expect("open");
        early
    };
    let (outcome, early) = tokio::join!(h.download(&req), watch);
    assert_eq!(early, 0);
    assert!(read(&done(outcome)) == whole);
}

/// Pieces far larger than the first: what does not fit is asked for again in its turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_piece_larger_than_expected_waits_its_turn() {
    let (site, addr) = Site::start().await;
    let names: Vec<_> = (0..8).map(|n| format!("s{n}.ts")).collect();
    let mut whole = Vec::new();
    for (n, name) in names.iter().enumerate() {
        let len = if n == 0 { 1000 } else { 200_000 };
        let mut data = pattern(len, n as u64);
        data[0] = 0x47;
        whole.extend_from_slice(&data);
        site.put(&format!("/g/{name}"), data);
    }
    site.put("/g/index.m3u8", playlist("", &names));
    let h = Harness::new(EngineConfig {
        hls_buffer_bytes: 300_000,
        ..test_config()
    });
    let url = format!("http://{addr}/g/index.m3u8");
    assert!(read(&done(h.download(&job(&url, &h, None)).await)) == whole);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_size_limit_holds() {
    let (site, addr) = Site::start().await;
    ts_video(&site, "/s", 4, 1);
    let h = Harness::new(test_config());
    let mut req = job(&format!("http://{addr}/s/index.m3u8"), &h, None);
    req.policy.max_file_bytes = Some(50_000);
    let e = failed(h.download(&req).await);
    assert!(e.message.contains("allowed"), "{e}");
    assert_eq!(std::fs::read_dir(h.out()).expect("out").count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_before_downloading() {
    let (site, addr) = Site::start().await;
    mp4_video(&site, 3);
    let h = Harness::new(test_config());
    let inspect = async |path: &str| {
        let url = url::Url::parse(&format!("http://{addr}{path}")).expect("url");
        h.engine
            .inspect_hls(&url, Vec::new(), Cookies::default())
            .await
    };
    let info = inspect("/film/master.m3u8").await.expect("info");
    assert_eq!(info.title.as_deref(), Some("film"));
    assert_eq!((info.seconds, info.problem), (6, None));
    assert_eq!(info.qualities.len(), 1);
    assert_eq!(info.qualities[0].height, Some(360));
    assert_eq!(info.qualities[0].estimated_bytes, Some(675_000));
    assert_eq!(site.requests("/film/v/s0.m4s"), 0);

    let pieces = vec!["s0.ts".to_string()];
    site.put(
        "/e.m3u8",
        playlist("#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\"\n", &pieces),
    );
    site.put("/l.m3u8", "#EXTM3U\n#EXTINF:2,\ns0.ts\n");
    site.put("/page.m3u8", "<html>");
    let info = inspect("/e.m3u8").await.expect("info");
    assert_eq!(info.problem, Some(HlsProblem::Encrypted));
    let info = inspect("/l.m3u8").await.expect("info");
    assert_eq!((info.problem, info.seconds), (Some(HlsProblem::Live), 0));
    assert_eq!(info.qualities.len(), 1);
    let e = inspect("/page.m3u8").await.expect_err("a page");
    assert!(e.to_string().contains("not a video playlist"), "{e}");
}

// ---- DASH -------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn dash_picture_and_sound_in_one_file() {
    let (site, addr) = Site::start().await;
    mp4_video(&site, 4);
    dash_manifest(&site, 4, "");
    let h = Harness::new(test_config());
    let url = format!("http://{addr}/film/manifest.mpd");
    let info = h
        .engine
        .inspect_hls(&url.parse().expect("url"), Vec::new(), Cookies::default())
        .await
        .expect("info");
    assert_eq!(info.title.as_deref(), Some("film"));
    assert_eq!((info.seconds, info.problem), (8, None));
    assert_eq!(info.qualities[0].height, Some(360));
    assert_eq!(info.qualities[0].estimated_bytes, Some(900_000));

    let r = done(h.download(&job(&url, &h, None)).await);
    let file = read(&r);
    assert_eq!(r.path, h.out().join("film.mp4"));
    assert_eq!(
        read_tracks(&file),
        [(b"vide".to_vec(), 1), (b"soun".to_vec(), 2)]
    );
    assert_eq!(read_fragments(&file), expected_fragments(4));
}

#[tokio::test(flavor = "multi_thread")]
async fn dash_pause_and_resume() {
    stop_and_go_on("manifest.mpd", false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dash_resume_after_a_crash() {
    stop_and_go_on("manifest.mpd", true).await;
}

/// One side as one file: initialisation section, maybe an index, fragments. Returns
/// the lengths of the first two.
fn one_file(site: &Site, path: &str, side: &str, count: usize, indexed: bool) -> (usize, usize) {
    let (handler, entry) = if side == "v" {
        (b"vide", b"avc1")
    } else {
        (b"soun", b"mp4a")
    };
    let head = init(1, handler, 1000, entry);
    let pieces: Vec<_> = (0..count)
        .map(|n| fragment(1, n as u32, &[&sample(side, n)], Addressing::Moof))
        .collect();
    let index = if indexed {
        let sizes: Vec<_> = pieces.iter().map(|p| (p.len() as u32, 2000)).collect();
        sidx(1000, &sizes)
    } else {
        Vec::new()
    };
    let lengths = (head.len(), index.len());
    site.put(path, [head, index, pieces.concat()].concat());
    lengths
}

fn file_manifest(site: &Site, segments: &[String; 2]) {
    let set = |mime: &str, file: &str, inside: &str| {
        format!(
            "<AdaptationSet mimeType=\"{mime}\"><Representation><BaseURL>{file}</BaseURL>\
             {inside}</Representation></AdaptationSet>"
        )
    };
    let manifest = format!(
        "<MPD mediaPresentationDuration=\"PT8S\"><Period>{}{}</Period></MPD>",
        set("video/mp4", "v.mp4", &segments[0]),
        set("audio/mp4", "a.mp4", &segments[1]),
    );
    site.put("/one/manifest.mpd", manifest);
}

/// Download `/one/manifest.mpd` and check that picture and sound are all there.
async fn whole_video(addr: SocketAddr) {
    let h = Harness::new(test_config());
    let url = format!("http://{addr}/one/manifest.mpd");
    let r = done(h.download(&job(&url, &h, None)).await);
    let mut fragments: Vec<_> = read_fragments(&read(&r))
        .into_iter()
        .map(|(_, track, data)| (track, data))
        .collect();
    fragments.sort();
    let mut expected: Vec<_> = expected_fragments(4)
        .into_iter()
        .map(|(_, track, data)| (track, data))
        .collect();
    expected.sort();
    assert_eq!(fragments, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn dash_files_with_the_index_the_manifest_names() {
    let (site, addr) = Site::start().await;
    let segments = ["v", "a"].map(|side| {
        let (head, index) = one_file(&site, &format!("/one/{side}.mp4"), side, 4, true);
        format!(
            "<SegmentBase indexRange=\"{head}-{}\"><Initialization range=\"0-{}\"/>\
             </SegmentBase>",
            head + index - 1,
            head - 1
        )
    });
    file_manifest(&site, &segments);
    whole_video(addr).await;
    // Init, index and four pieces of each.
    assert_eq!(site.requests("/one/v.mp4"), 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn dash_files_without_a_named_index() {
    for indexed in [true, false] {
        let (site, addr) = Site::start().await;
        for side in ["v", "a"] {
            one_file(&site, &format!("/one/{side}.mp4"), side, 4, indexed);
        }
        file_manifest(&site, &[String::new(), String::new()]);
        whole_video(addr).await;
        // The start, the initialisation section, then the pieces (or all in one).
        let expected = if indexed { 6 } else { 3 };
        assert_eq!(site.requests("/one/v.mp4"), expected, "{indexed}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dash_that_is_refused() {
    let (site, addr) = Site::start().await;
    mp4_video(&site, 2);
    let h = Harness::new(test_config());
    let url = format!("http://{addr}/film/manifest.mpd");
    let inspect = async || {
        h.engine
            .inspect_hls(&url.parse().expect("url"), Vec::new(), Cookies::default())
            .await
            .expect("info")
    };
    dash_manifest(&site, 2, "<ContentProtection schemeIdUri=\"urn:uuid:x\"/>");
    assert_eq!(inspect().await.problem, Some(HlsProblem::Encrypted));
    let e = failed(h.download(&job(&url, &h, None)).await);
    assert_eq!(e.class, ErrorClass::Permanent);
    assert!(e.message.contains("encrypted"), "{e}");

    site.put("/film/manifest.mpd", "<MPD type=\"dynamic\"/>");
    assert_eq!(inspect().await.problem, Some(HlsProblem::Live));
    let asked: Vec<_> = site.log().iter().map(|s| s.uri.clone()).collect();
    assert!(
        asked.iter().all(|u| u == "/film/manifest.mpd"),
        "neither a licence nor a piece: {asked:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn dash_keeps_logins_and_this_network_to_itself() {
    let (site, addr) = Site::start().await;
    let (other, elsewhere) = Site::start().await;
    let port = addr.port();
    let h = Harness::new(EngineConfig {
        debug_resolve: vec![("video.example.test".into(), addr)],
        ..test_config()
    });
    mp4_video(&site, 2);
    // The sound from another origin: no cookie goes there.
    other.put("/a/init.mp4", init(1, b"soun", 1000, b"mp4a"));
    for n in 0..2 {
        let piece = fragment(1, n, &[&sample("a", n as usize)], Addressing::Moof);
        other.put(&format!("/a/s{n}.m4s"), piece);
    }
    let set = |base: &str, mime: &str, id: &str| {
        format!(
            "<AdaptationSet mimeType=\"{mime}\"><BaseURL>{base}</BaseURL>\
             <Representation id=\"{id}\"/></AdaptationSet>"
        )
    };
    let manifest = |sound: &str| {
        format!(
            "<MPD mediaPresentationDuration=\"PT4S\"><Period><SegmentTemplate duration=\"2\" \
             startNumber=\"0\" initialization=\"init.mp4\" media=\"s$Number$.m4s\"/>{}{}\
             </Period></MPD>",
            set("v/", "video/mp4", "v"),
            set(sound, "audio/mp4", "a"),
        )
    };
    let far = format!("http://localhost:{}/a/", elsewhere.port());
    site.put("/film/manifest.mpd", manifest(&far));
    let mut req = job(&format!("http://{addr}/film/manifest.mpd"), &h, None);
    req.cookies = Cookies::from_header("session=abc");
    done(h.download(&req).await);
    assert!(
        site.log()
            .iter()
            .all(|s| s.headers["cookie"] == "session=abc")
    );
    assert_eq!(other.log().len(), 3);
    assert!(
        other
            .log()
            .iter()
            .all(|s| !s.headers.contains_key("cookie"))
    );

    // A public manifest cannot point inside.
    site.put(
        "/film/manifest.mpd",
        manifest(&format!("http://127.0.0.1:{port}/inside/")),
    );
    let url = format!("http://video.example.test:{port}/film/manifest.mpd");
    let e = failed(h.download(&job(&url, &h, None)).await);
    assert!(e.message.contains("refusing an address"), "{e}");
    assert_eq!(site.requests("/inside/init.mp4"), 0);
}
