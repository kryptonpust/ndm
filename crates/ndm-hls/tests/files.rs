//! Joining two whole files.
#![allow(missing_docs)]

use std::io::Cursor;

use ndm_hls::synth::{Addressing, fragment, init, read_fragments, read_tracks};
use ndm_hls::{HlsError, JoinError, file_layout, join_files, sidx_pieces};

/// A file whose fragments begin at the given seconds.
fn file(handler: &[u8; 4], entry: &[u8; 4], pieces: &[(u32, &[u8])]) -> Vec<u8> {
    let mut out = init(1, handler, 1000, entry);
    for (second, data) in pieces {
        // One gives the position of its data from the start of the file.
        let how = match second % 2 {
            0 => Addressing::Moof,
            _ => Addressing::Explicit(out.len() as u64),
        };
        out.extend(fragment(1, *second, &[data], how));
    }
    out
}

fn picture() -> Vec<u8> {
    file(b"vide", b"avc1", &[(0, b"P0"), (5, b"P5"), (8, b"P8")])
}

fn sound() -> Vec<u8> {
    file(
        b"soun",
        b"mp4a",
        &[(0, b"s0"), (3, b"s3"), (6, b"s6"), (9, b"s9")],
    )
}

fn join(video: &[u8], audio: &[u8]) -> Result<Vec<u8>, JoinError> {
    let mut out = Cursor::new(Vec::new());
    join_files(
        &mut Cursor::new(video),
        &mut Cursor::new(audio),
        &mut out,
        || false,
    )?;
    Ok(out.into_inner())
}

#[test]
fn picture_and_sound_alternate_by_time_and_the_index_finds_them() {
    let out = join(&picture(), &sound()).expect("join");
    let tracks: Vec<_> = read_tracks(&out).into_iter().map(|t| t.1).collect();
    assert_eq!(tracks, [1, 2]);
    let found = read_fragments(&out);
    let order: Vec<_> = found.iter().map(|(_, t, d)| (*t, d.as_slice())).collect();
    let want: [(u32, &[u8]); 7] = [
        (1, b"P0"),
        (2, b"s0"),
        (2, b"s3"),
        (1, b"P5"),
        (2, b"s6"),
        (1, b"P8"),
        (2, b"s9"),
    ];
    assert_eq!(order, want);
    assert!(found.iter().map(|f| f.0).eq(1..=7), "numbered in order");

    let at = file_layout(&out).expect("layout").sidx.expect("an index");
    let pieces = sidx_pieces(&out[at.clone()], at.start as u64).expect("index");
    let seconds: Vec<_> = pieces.iter().map(|p| p.1).collect();
    assert_eq!(
        seconds,
        [5.0, 3.0, 0.0],
        "these samples do not say how long"
    );
    let mut next = at.end as u64;
    for (range, _) in &pieces {
        assert_eq!(range.offset, next);
        let start = range.offset as usize;
        assert_eq!(&out[start + 4..start + 8], b"moof");
        let first = &read_fragments(&out[start..])[0];
        assert_eq!(first.1, 1, "begins with a picture");
        next += range.len;
    }
    assert_eq!(next, out.len() as u64, "to the end of the file");
}

#[test]
fn broken_files_are_errors() {
    let (p, s) = (picture(), sound());
    for n in 0..p.len() {
        // Cut between two fragments, it is a shorter video.
        if let Ok(out) = join(&p[..n], &s) {
            assert!(!read_fragments(&out).is_empty());
        }
        let _ = join(&s, &p[..n]);
        let mut bad = p.clone();
        bad[n] ^= 0xff;
        let _ = join(&bad, &s);
    }
    assert!(join(&p[..p.len() - 1], &s).is_err(), "cut short");
    assert!(join(&p, &[]).is_err());
    assert!(join(b"<html>not a video</html>", &s).is_err());
    let secret = file(b"vide", b"encv", &[(0, b"x")]);
    let why = join(&secret, &s).expect_err("encrypted");
    assert!(matches!(why, JoinError::Video(HlsError::Encrypted)));
    let mut out = Cursor::new(Vec::new());
    let why = join_files(&mut Cursor::new(&p), &mut Cursor::new(&s), &mut out, || {
        true
    });
    assert!(matches!(why, Err(JoinError::Stopped)));
}
