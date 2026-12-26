//! YouTube videos, with a script in the place of `yt-dlp`: nothing here uses the network.
#![allow(missing_docs)]
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use common::{Harness, test_config};
use ndm_engine::{Engine, EngineConfig, JobOutcome, Progress, YouTubeConfig, youtube_work_dir};
use ndm_hls::synth;
use ndm_types::{ErrorClass, HlsProblem, JobId, JobRequest, JobState, Source};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const PAGE: &str = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
const LOOK: &str = r#"{"id":"jNQXAC9IVRw","title":"Me at/the zoo","duration":19,"live_status":"LIVE",
"formats":[
{"format_id":"140","ext":"m4a","protocol":"https","vcodec":"none","acodec":"mp4a","filesize":4},
{"format_id":"136","ext":"mp4","protocol":"https","vcodec":"avc1","acodec":"none","width":1280,"height":720,"filesize":8}
]}"#;
/// In the script: put the two files there, as `yt-dlp` does.
const FETCH: &str = "cp \"$D/v\" video.f136.mp4; cp \"$D/a\" video.f140.m4a";

/// `fetch`: what the script does instead of downloading.
fn harness(dir: &Path, live: &str, fetch: &str) -> Harness {
    let program = dir.join("yt-dlp");
    for (name, kind, entry, data) in [
        ("v", b"vide", b"avc1", b"picture"),
        ("a", b"soun", b"mp4a", b"sounds!"),
    ] {
        let mut file = synth::init(1, kind, 1000, entry);
        file.extend(synth::fragment(1, 0, &[data], synth::Addressing::Moof));
        std::fs::write(dir.join(name), file).expect("track");
    }
    std::fs::write(dir.join("look.json"), LOOK.replace("LIVE", live)).expect("look");
    let script = format!(
        "#!/bin/sh\nD='{}'\nprintf '%s\\n' \"$*\" >>\"$D/calls\"\ncase \"$*\" in\n\
         *--dump-single-json*) cat \"$D/look.json\"; exit 0;;\nesac\n{fetch}\n",
        dir.display()
    );
    std::fs::write(&program, script).expect("script");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("mode");
    Harness::new(EngineConfig {
        youtube: Some(YouTubeConfig {
            program: Some(program),
            keep_in: None,
        }),
        ..test_config()
    })
}

fn submit(h: &Harness) -> JobId {
    let source = Source::hls(PAGE, Some(720)).expect("source");
    let req = JobRequest::to_dir(source, h.dir.path().join("out"));
    h.engine.submit(&req, false).expect("submit").id
}

async fn run(engine: &Engine, id: JobId, cancel: CancellationToken) -> (JobOutcome, Progress) {
    let (tx, rx) = watch::channel(Progress::default());
    let done = tokio::time::timeout(Duration::from_secs(20), engine.run_job(id, cancel, tx))
        .await
        .expect("in time")
        .expect("run");
    (done, rx.borrow().clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_video_is_looked_at_and_saved_under_its_title() {
    let d = tempfile::tempdir().expect("dir");
    let h = harness(
        d.path(),
        "not_live",
        &format!("echo 'NDM-PROGRESS 136 8 8'\necho 'NDM-PROGRESS 140 4 4'\n{FETCH}"),
    );
    let url = PAGE.parse().expect("url");
    let info = h
        .engine
        .inspect_hls(&url, Vec::new(), Default::default())
        .await
        .expect("info");
    assert_eq!(info.title.as_deref(), Some("Me at/the zoo"));
    assert_eq!((info.qualities[0].height, info.seconds), (Some(720), 19));

    let id = submit(&h);
    let (JobOutcome::Done(receipt), p) = run(&h.engine, id, CancellationToken::new()).await else {
        panic!("not done");
    };
    assert_eq!(receipt.path.file_name().expect("name"), "Me at-the zoo.mp4");
    let file = std::fs::read(&receipt.path).expect("file");
    let joined = synth::read_fragments(&file);
    let want = [(1, 1, b"picture".to_vec()), (2, 2, b"sounds!".to_vec())];
    assert_eq!(joined, want);
    assert_eq!((p.total, p.phase), (Some(file.len() as u64), "done"));
    let left = std::fs::read_dir(h.dir.path().join("out")).expect("out");
    assert_eq!(left.count(), 1, "nothing else stays");
    let calls = std::fs::read_to_string(d.path().join("calls")).expect("calls");
    assert!(
        calls
            .lines()
            .all(|l| l.starts_with("--ignore-config --no-playlist"))
    );
    assert!(calls.contains("--format 136,140 ") && !calls.contains("ffmpeg"));
    assert!(calls.contains("res:720") && calls.contains(&format!("-- {PAGE}")));
}

#[tokio::test(flavor = "multi_thread")]
async fn pausing_ends_every_program_and_a_later_run_goes_on() {
    let d = tempfile::tempdir().expect("dir");
    let h = harness(
        d.path(),
        "not_live",
        &format!(
            "if [ -e video.f136.mp4.part ]; then {FETCH}; exit 0; fi\n\
         printf 1234 >video.f136.mp4.part\necho 'NDM-PROGRESS 136 4 8'\n\
         sleep 300 & echo $! >\"$D/pid\"\nwait"
        ),
    );
    let id = submit(&h);
    let cancel = CancellationToken::new();
    let pid = d.path().join("pid");
    let stop = async {
        while !std::fs::read_to_string(&pid).is_ok_and(|p| p.ends_with('\n')) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancel.cancel();
    };
    let ((outcome, p), ()) = tokio::join!(run(&h.engine, id, cancel.clone()), stop);
    assert_eq!(outcome, JobOutcome::Paused);
    assert_eq!((p.bytes_done, p.total), (4, Some(12)));
    let stored = h.engine.store().load_segments(id).expect("segments");
    assert_eq!((stored.len(), stored[0].done, stored[0].end), (1, 4, 12));
    let child = std::fs::read_to_string(&pid).expect("pid");
    let state = std::fs::read_to_string(format!("/proc/{}/stat", child.trim()));
    // Gone, or dead and not yet collected.
    assert!(state.is_err() || state.is_ok_and(|s| s.contains(") Z ")));

    let (outcome, _) = run(&h.engine, id, CancellationToken::new()).await;
    assert!(matches!(outcome, JobOutcome::Done(_)), "{outcome:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_says_why_and_keeps_what_is_there() {
    let d = tempfile::tempdir().expect("dir");
    let h = harness(
        d.path(),
        "not_live",
        "printf 12 >video.f136.mp4.part\necho 'ERROR: [youtube] jNQXAC9IVRw: Private video' >&2\nexit 1",
    );
    let id = submit(&h);
    let (JobOutcome::Failed(e), _) = run(&h.engine, id, CancellationToken::new()).await else {
        panic!("not failed");
    };
    assert_eq!(
        (e.class, e.message.as_str()),
        (ErrorClass::Local, "Private video (yt-dlp)")
    );
    let job = h.engine.store().get_job(id).expect("job");
    let work = youtube_work_dir(&job.resolved.expect("resolved").part_path);
    assert!(work.join("video.f136.mp4.part").is_file());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_broadcast_is_refused() {
    let d = tempfile::tempdir().expect("dir");
    let h = harness(d.path(), "is_live", "exit 9");
    let url = PAGE.parse().expect("url");
    let info = h
        .engine
        .inspect_hls(&url, Vec::new(), Default::default())
        .await;
    assert_eq!(info.expect("info").problem, Some(HlsProblem::Live));
    let id = submit(&h);
    let (outcome, _) = run(&h.engine, id, CancellationToken::new()).await;
    assert!(matches!(outcome, JobOutcome::Failed(_)), "{outcome:?}");
    let state = h.engine.store().get_job(id).expect("job").state;
    assert!(matches!(state, JobState::Failed(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_cannot_be_joined_are_not_gone_on_with() {
    let d = tempfile::tempdir().expect("dir");
    let broken = format!("{FETCH}; printf x >>video.f136.mp4");
    let h = harness(d.path(), "not_live", &broken);
    let id = submit(&h);
    let (JobOutcome::Failed(e), _) = run(&h.engine, id, CancellationToken::new()).await else {
        panic!("not failed");
    };
    assert!(e.message.contains("cut short"), "{e:?}");
    let job = h.engine.store().get_job(id).expect("job");
    assert!(!youtube_work_dir(&job.resolved.expect("resolved").part_path).exists());
}
