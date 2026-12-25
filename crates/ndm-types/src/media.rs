//! File names: which can be played, and the order a person expects.

use std::cmp::Ordering;

const VIDEO: &[(&str, &str)] = &[
    ("mp4", "video/mp4"),
    ("m4v", "video/mp4"),
    ("mkv", "video/x-matroska"),
    ("webm", "video/webm"),
    ("mov", "video/quicktime"),
    ("avi", "video/x-msvideo"),
    ("ts", "video/mp2t"),
    ("m2ts", "video/mp2t"),
    ("mpg", "video/mpeg"),
    ("mpeg", "video/mpeg"),
    ("wmv", "video/x-ms-wmv"),
    ("flv", "video/x-flv"),
    ("ogv", "video/ogg"),
    ("3gp", "video/3gpp"),
];
const AUDIO: &[(&str, &str)] = &[
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("m4b", "audio/mp4"),
    ("aac", "audio/aac"),
    ("flac", "audio/flac"),
    ("ogg", "audio/ogg"),
    ("opus", "audio/ogg"),
    ("wav", "audio/x-wav"),
];

/// The media type of a video or audio file, `None` for anything else.
pub fn media_type(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    VIDEO
        .iter()
        .chain(AUDIO)
        .find(|(e, _)| *e == ext)
        .map(|(_, t)| *t)
}

/// Whether a media player can open a file of this name.
pub fn is_playable(name: &str) -> bool {
    media_type(name).is_some()
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// "e2" before "e10", without regard to case.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        let (Some(&x), Some(&y)) = (a.peek(), b.peek()) else {
            return a.peek().is_some().cmp(&b.peek().is_some());
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let number = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                let mut s = String::new();
                while let Some(d) = it.next_if(char::is_ascii_digit) {
                    if !(s.is_empty() && d == '0') {
                        s.push(d);
                    }
                }
                s
            };
            let (m, n) = (number(&mut a), number(&mut b));
            match m.len().cmp(&n.len()).then_with(|| m.cmp(&n)) {
                Ordering::Equal => {}
                o => return o,
            }
        } else {
            match x.to_lowercase().cmp(y.to_lowercase()) {
                Ordering::Equal => {
                    a.next();
                    b.next();
                }
                o => return o,
            }
        }
    }
}

/// Paths by folder, then name, with numbers in numeric order.
pub fn by_path(a: &str, b: &str) -> Ordering {
    let ((da, na), (db, nb)) = (split(a), split(b));
    natural(da, db).then_with(|| natural(na, nb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(media_type("a/b.MKV"), Some("video/x-matroska"));
        assert!(is_playable("song.flac"));
        for n in ["a.iso", "mp4", "a.mp4.part", "", "a.srt"] {
            assert!(!is_playable(n), "{n}");
        }
    }

    #[test]
    fn order() {
        assert_eq!(natural("a01", "a1"), Ordering::Equal);
        assert_eq!(natural("A", "a"), Ordering::Equal);
        assert_eq!(natural("x", "x1"), Ordering::Less);
        assert_eq!(natural("9", "10"), Ordering::Less);
        assert_eq!(by_path("S2/e1", "S10/e1"), Ordering::Less);
        assert_eq!(
            by_path("z.txt", "a/b.txt"),
            Ordering::Less,
            "files before folders"
        );
    }
}
