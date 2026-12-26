//! Videos that a site sends in pieces, as every app treats them: which addresses are one,
//! which sites are closed, the quality to start with, and why one cannot be taken.

use ndm_types::{HlsInfo, HlsProblem, HlsQuality, Source, TypesError};

use crate::strings::Strings;

/// Taken when there is a choice: more is seldom needed, and much larger.
pub const USUAL_HEIGHT: u32 = 1080;

/// Not offered, whatever its form: the site's terms forbid it. The desktop programs take
/// single YouTube videos all the same (`ndm_types::youtube_page`), for the person only.
const CLOSED: [&str; 4] = [
    "youtube.com",
    "youtu.be",
    "youtube-nocookie.com",
    "googlevideo.com",
];

/// Is `url` the address of a video in pieces (`.m3u8` or `.mpd`)?
pub fn is_playlist(url: &str) -> bool {
    let Ok(Source::Http { url }) = Source::http(url) else {
        return false;
    };
    let path = url.path().to_ascii_lowercase();
    path.ends_with(".m3u8") || path.ends_with(".mpd")
}

/// Is `url` on a site whose videos are not offered?
pub fn is_closed(url: &str) -> bool {
    let Ok(Source::Http { url }) = Source::http(url) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    CLOSED.iter().any(|c| {
        host.strip_suffix(c)
            .is_some_and(|before| before.is_empty() || before.ends_with('.'))
    })
}

/// Why the video cannot be taken, in words.
pub fn problem_text(s: &Strings, problem: HlsProblem) -> String {
    s.t(match problem {
        HlsProblem::Encrypted => "video-encrypted",
        HlsProblem::Live => "video-live",
        HlsProblem::SeparateSoundInTs => "video-sound",
    })
}

/// A playing time: `2:05` or `1:02:05`.
pub fn length_text(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// The quality to start with, by its place in a list that has the best first.
pub fn start_quality(qualities: &[HlsQuality]) -> usize {
    let fits = |q: &HlsQuality| q.height.is_some_and(|h| h <= USUAL_HEIGHT);
    qualities.iter().position(fits).unwrap_or(0)
}

/// One quality, ready to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityRow {
    /// `1080p`, or words when the site offers no choice.
    pub label: String,
    /// `up to 1.2 GB`, when it can be guessed.
    pub size: Option<String>,
    /// The one that will be taken.
    pub chosen: bool,
}

/// The qualities of a video that can be taken, and the one chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Video {
    url: String,
    name: Option<String>,
    qualities: Vec<HlsQuality>,
    seconds: u64,
    chosen: usize,
}

impl Video {
    /// `name`: what the page calls it. The error says why it cannot be taken.
    pub fn new(
        s: &Strings,
        url: String,
        name: Option<String>,
        info: HlsInfo,
    ) -> Result<Self, String> {
        if let Some(p) = info.problem {
            return Err(problem_text(s, p));
        }
        Ok(Self {
            url,
            name: name.filter(|n| !n.trim().is_empty()).or(info.title),
            chosen: start_quality(&info.qualities),
            qualities: info.qualities,
            seconds: info.seconds,
        })
    }

    /// Another quality, by its place in the list.
    pub fn choose(&mut self, index: usize) {
        if index < self.qualities.len() {
            self.chosen = index;
        }
    }

    /// What to call it, if anything is known.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Its playing time in seconds (0: not known).
    pub fn seconds(&self) -> u64 {
        self.seconds
    }

    /// The picture height of the chosen quality.
    pub fn height(&self) -> Option<u32> {
        self.qualities.get(self.chosen).and_then(|q| q.height)
    }

    /// What to download.
    pub fn source(&self) -> Result<Source, TypesError> {
        let mut source = Source::hls(&self.url, self.height())?;
        if let Source::Hls { name, .. } = &mut source {
            name.clone_from(&self.name);
        }
        Ok(source)
    }

    /// The list to choose from.
    pub fn rows(&self, s: &Strings) -> Vec<QualityRow> {
        self.qualities
            .iter()
            .enumerate()
            .map(|(i, q)| QualityRow {
                label: match q.height {
                    Some(h) => format!("{h}p"),
                    None => s.t("video-only-quality"),
                },
                size: q
                    .estimated_bytes
                    .filter(|&n| n > 0)
                    .map(|n| s.f("video-size", &[("size", crate::format::size(n).into())])),
                chosen: i == self.chosen,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(heights: &[u32]) -> HlsInfo {
        HlsInfo {
            title: Some("film".into()),
            qualities: heights
                .iter()
                .map(|&h| HlsQuality {
                    height: Some(h),
                    width: None,
                    bandwidth: None,
                    estimated_bytes: Some(u64::from(h) * 1_000_000),
                })
                .collect(),
            seconds: 3725,
            problem: None,
        }
    }

    #[test]
    fn it_starts_with_a_usual_quality() {
        let s = Strings::en_us();
        let new = |h: &[u32]| Video::new(&s, "https://x.org/a.m3u8".into(), None, info(h)).unwrap();
        for (heights, want) in [
            (&[2160, 1080, 720][..], 1080),
            (&[2160], 2160),
            (&[480, 240], 480),
        ] {
            let Source::Hls { height, name, .. } = new(heights).source().unwrap() else {
                panic!("a video")
            };
            assert_eq!((height, name.as_deref()), (Some(want), Some("film")));
        }
        let mut v = new(&[1080, 720]);
        v.choose(1);
        v.choose(9);
        let rows = v.rows(&s);
        assert_eq!(length_text(v.seconds()), "1:02:05");
        assert_eq!(length_text(65), "1:05");
        assert_eq!(rows[1].size.as_deref(), Some("up to 720 MB"));
        assert!(rows[1].chosen && !rows[0].chosen);
    }

    #[test]
    fn what_cannot_be_taken_says_why() {
        let s = Strings::en_us();
        let mut i = info(&[720]);
        i.problem = Some(HlsProblem::Live);
        let why = Video::new(&s, "https://x.org/a.m3u8".into(), None, i).unwrap_err();
        assert_eq!(why, s.t("video-live"));
        for p in [HlsProblem::Encrypted, HlsProblem::SeparateSoundInTs] {
            assert!(!problem_text(&s, p).starts_with("video-"));
        }
    }

    #[test]
    fn what_is_a_playlist_and_what_is_closed() {
        assert!(is_playlist("https://x.org/a/Master.M3U8?t=1"));
        assert!(is_playlist("http://x.org/a/manifest.mpd"));
        assert!(!is_playlist("https://x.org/a.mp4?from=b.m3u8"));
        assert!(!is_playlist("ftp://x.org/a.m3u8"));
        for no in [
            "https://manifest.googlevideo.com/x.m3u8",
            "https://youtube.com/",
            "https://m.youtube.com./w",
        ] {
            assert!(is_closed(no), "{no}");
        }
        assert!(!is_closed("https://notyoutube.com/x.m3u8"));
    }
}
