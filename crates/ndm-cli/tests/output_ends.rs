//! Whoever reads the output of `ndm` gets its end, also when that `ndm` started the daemon.
#![allow(missing_docs)]

use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn ndm(home: &std::path::Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ndm"));
    c.arg("--home").arg(home).args(["--mesh-net", "off"]);
    c.args(args)
        .env_remove("NDM_DB")
        .env_remove("NDM_CACHE_DIR");
    c.stdin(Stdio::null());
    c
}

#[test]
fn the_daemon_does_not_hold_the_output_open() {
    let dir = tempfile::tempdir().expect("tmp");
    let mut first = ndm(dir.path(), &["list"]);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(first.output()));
    let first = rx.recv_timeout(Duration::from_secs(60));

    // The daemon is there, and goes, before anything is judged: none may stay behind.
    let status = ndm(dir.path(), &["daemon", "status"])
        .output()
        .expect("runs");
    let stop = ndm(dir.path(), &["daemon", "stop"]).output().expect("runs");

    let first = first.expect("the output ends").expect("runs");
    assert!(first.status.success(), "{first:?}");
    assert!(status.status.success(), "it still ran: {status:?}");
    assert!(stop.status.success(), "{stop:?}");
}
