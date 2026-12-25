//! Joining tracks, and what happens to broken or hostile files.
#![allow(missing_docs)]

use ndm_hls::synth::{Addressing, fragment, init, muxed_fragment, read_fragments, read_tracks};
use ndm_hls::{HlsError, Rewrite, Side, check_init, join_init, rewrite_fragment};

fn video_init() -> Vec<u8> {
    init(1, b"vide", 1000, b"avc1")
}

fn audio_init() -> Vec<u8> {
    // The same track number as the picture, as sites do it.
    init(1, b"soun", 48_000, b"mp4a")
}

#[test]
fn two_tracks_in_one() {
    let (joined, joiner) = join_init(&video_init(), &audio_init()).expect("join");
    assert_eq!(
        read_tracks(&joined),
        [(b"vide".to_vec(), 1), (b"soun".to_vec(), 2)]
    );
    check_init(&joined).expect("an initialisation section");

    let mut sequence = 1;
    let mut file = joined.clone();
    for (side, data) in [(Side::Video, b"picture"), (Side::Audio, b"sounds!")] {
        let piece = fragment(1, 7, &[&data[..3], &data[3..]], Addressing::Moof);
        let how = Rewrite {
            source_offset: 0,
            track: Some(joiner.track(side)),
        };
        file.extend(rewrite_fragment(&piece, how, &mut sequence).expect("rewrite"));
    }
    assert_eq!(sequence, 3);
    assert_eq!(
        read_fragments(&file),
        [(1, 1, b"picture".to_vec()), (2, 2, b"sounds!".to_vec())]
    );
    // What only describes one piece is gone.
    assert!(!file.windows(4).any(|w| w == b"styp"));
}

#[test]
fn explicit_positions_become_relative() {
    // A byte range: the piece starts at 5000 of its resource.
    let piece = fragment(4, 1, &[b"abcdef"], Addressing::Explicit(5000));
    let how = Rewrite {
        source_offset: 5000,
        track: Some((4, 2)),
    };
    let out = rewrite_fragment(&piece, how, &mut 9).expect("rewrite");
    assert_eq!(read_fragments(&out), [(9, 2, b"abcdef".to_vec())]);
    // The wrong place is noticed, not read.
    let how = Rewrite {
        source_offset: 0,
        track: None,
    };
    assert!(matches!(
        rewrite_fragment(&piece, how, &mut 1),
        Err(HlsError::Malformed(_))
    ));
}

#[test]
fn a_track_that_is_not_wanted_is_left_out() {
    let mut piece = fragment(1, 1, &[b"keep"], Addressing::Moof);
    piece.extend(fragment(3, 1, &[b"drop"], Addressing::Moof));
    let how = Rewrite {
        source_offset: 0,
        track: Some((1, 1)),
    };
    let out = rewrite_fragment(&piece, how, &mut 1).expect("rewrite");
    assert_eq!(read_fragments(&out), [(1, 1, b"keep".to_vec())]);
}

#[test]
fn two_tracks_in_one_fragment_keep_their_data() {
    let piece = muxed_fragment(b"picture", b"sound");
    let out = rewrite_fragment(&piece, Rewrite::default(), &mut 5).expect("rewrite");
    // Both now count from the `moof`, so each says where its data is.
    assert_eq!(
        read_fragments(&out),
        [(5, 1, b"picture".to_vec()), (5, 2, b"sound".to_vec())]
    );
}

#[test]
fn encrypted_samples_are_refused() {
    let locked = init(1, b"vide", 1000, b"encv");
    assert_eq!(check_init(&locked), Err(HlsError::Encrypted));
    assert_eq!(join_init(&locked, &audio_init()), Err(HlsError::Encrypted));
}

/// Every cut, and every word turned into a huge or tiny number: an error or a
/// result, never a panic.
#[test]
fn hostile_input() {
    let piece = fragment(1, 1, &[b"abc", b"defg"], Addressing::Explicit(0));
    let init = video_init();
    let how = Rewrite {
        source_offset: 0,
        track: Some((1, 2)),
    };
    for cut in 0..init.len() {
        assert!(join_init(&init[..cut], &audio_init()).is_err(), "{cut}");
    }
    for cut in 0..piece.len() {
        assert!(
            rewrite_fragment(&piece[..cut], how, &mut 1).is_err(),
            "{cut}"
        );
    }
    for value in [0u32, 1, 2, 7, 8, 9, 0x7fff_ffff, 0x8000_0000, u32::MAX] {
        for at in 0..piece.len().saturating_sub(3) {
            let mut bad = piece.clone();
            bad[at..at + 4].copy_from_slice(&value.to_be_bytes());
            let _ = rewrite_fragment(&bad, how, &mut 1);
        }
        for at in 0..init.len() - 3 {
            let mut bad = init.clone();
            bad[at..at + 4].copy_from_slice(&value.to_be_bytes());
            let _ = join_init(&bad, &audio_init());
            let _ = join_init(&video_init(), &bad);
            let _ = check_init(&bad);
        }
    }
}

proptest::proptest! {
    #[test]
    fn never_panics(data: Vec<u8>) {
        let _ = check_init(&data);
        let _ = join_init(&data, &data);
        let _ = rewrite_fragment(&data, Rewrite::default(), &mut 0);
    }
}
