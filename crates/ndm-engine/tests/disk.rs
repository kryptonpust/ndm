//! Out-of-space handling: the job parks in `Waiting(disk_space)` (resumable,
//! progress kept) instead of failing.
#![allow(missing_docs)]

mod common;

use common::{Behavior, Fixture, Harness, pattern, request, test_config};
use ndm_engine::JobOutcome;
use ndm_types::{JobState, WAIT_DISK_SPACE};

/// A file bigger than the free space is refused *before* any bytes are fetched
/// or space is allocated, and the job can be resumed once space exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn insufficient_space_parks_the_job_and_it_resumes_later() {
    let data = pattern(300_000, 61);
    let fx = Fixture::start(
        vec![data.clone()],
        Behavior {
            // The server claims an absurd size: more than any disk has free.
            advertise_len: Some(1 << 60),
            ..Behavior::default()
        },
    )
    .await;
    let h = Harness::new(test_config());
    let job = h
        .engine
        .submit(&request(&fx.url("/file"), &h.out(), 4), false)
        .expect("submit");

    let outcome = h.run(job.id).await;
    let JobOutcome::Waiting(why) = outcome else {
        panic!("expected Waiting, got {outcome:?}")
    };
    assert!(why.contains("bytes needed"), "{why}");
    let state = h.store.get_job(job.id).expect("job").state;
    assert_eq!(state, JobState::Waiting(WAIT_DISK_SPACE.into()));
    assert!(
        h.store
            .resumable_jobs()
            .expect("resumable")
            .iter()
            .any(|j| j.id == job.id),
        "a waiting job must be picked up by the next run"
    );
    let events: Vec<_> = h.store.events_for(job.id).expect("events");
    assert!(events.iter().any(|e| e.kind == "waiting"));
    // Only the resolve probe went out; no body was fetched.
    assert_eq!(fx.get_requests().len(), 1);
    let leftovers = std::fs::read_dir(h.out())
        .map(|d| d.flatten().count())
        .unwrap_or(0);
    assert_eq!(leftovers, 0, "nothing was allocated");

    // Space "appears" (the server now tells the truth) and the same job completes.
    fx.set(|b| b.advertise_len = None);
    let JobOutcome::Done(r) = h.run(job.id).await else {
        panic!("expected Done after resuming")
    };
    assert!(std::fs::read(&r.path).expect("read") == data);
    assert_eq!(h.store.get_job(job.id).expect("job").state, JobState::Done);
}
