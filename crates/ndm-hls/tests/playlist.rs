//! Reading playlists and choosing a quality.
#![allow(missing_docs)]

use ndm_hls::{
    ByteRange, HlsError, MAX_PIECES, MAX_TEXT, MAX_VARIANTS, Master, Media, Playlist, choose, parse,
};
use url::Url;

fn base() -> Url {
    Url::parse("https://e.test/v/a/index.m3u8?sig=1").expect("url")
}

fn read(text: &str) -> Result<Playlist, HlsError> {
    parse(&base(), text)
}

fn media(text: &str) -> Media {
    match read(text).expect("parse") {
        Playlist::Media(m) => m,
        Playlist::Master(_) => panic!("a master playlist"),
    }
}

fn master(text: &str) -> Master {
    match read(text).expect("parse") {
        Playlist::Master(m) => m,
        Playlist::Media(_) => panic!("a media playlist"),
    }
}

#[test]
fn media_with_bom_crlf_unknown_tags_and_relative_addresses() {
    let m = media(
        "\u{feff}#EXTM3U\r\n#EXT-X-VERSION:3\r\n#EXT-X-SOMETHING-NEW:1\r\n# a comment\r\n\
         #EXTINF:10,\r\ns0.ts\r\n\r\n#EXTINF:9.5,title, with commas\r\n../b/s1.ts?x=2\r\n\
         #EXT-X-DISCONTINUITY\r\n#EXTINF:4\r\n//other.test/s2.ts\r\n#EXT-X-ENDLIST\r\n",
    );
    let urls: Vec<_> = m.pieces.iter().map(|p| p.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "https://e.test/v/a/s0.ts",
            "https://e.test/v/b/s1.ts?x=2",
            "https://other.test/s2.ts"
        ]
    );
    assert!((m.seconds() - 23.5).abs() < 1e-9);
    assert_eq!((m.ended, m.encrypted, m.discontinuities), (true, false, 1));
    assert_eq!(m.check(), Ok(()));
}

#[test]
fn byte_ranges_and_init() {
    let m = media(
        "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MAP:URI=\"all.mp4\",BYTERANGE=\"700@0\"\n\
         #EXTINF:2,\n#EXT-X-BYTERANGE:100@700\nall.mp4\n#EXTINF:2,\n#EXT-X-BYTERANGE:50\nall.mp4\n",
    );
    assert!(m.ended, "VOD without an end mark");
    assert_eq!(
        m.init.expect("init").byte_range,
        Some(ByteRange {
            offset: 0,
            len: 700
        })
    );
    assert_eq!(
        m.pieces[1].byte_range,
        Some(ByteRange {
            offset: 800,
            len: 50
        })
    );
}

#[test]
fn live_and_encrypted_are_told_apart() {
    let live = media("#EXTM3U\n#EXTINF:2,\na.ts\n");
    assert_eq!(live.check(), Err(HlsError::Live));
    for method in ["AES-128", "SAMPLE-AES", "SAMPLE-AES-CTR", "something"] {
        // A key address that is no URL at all: it must not even be looked at.
        let m = media(&format!(
            "#EXTM3U\n#EXT-X-KEY:METHOD={method},URI=\"skd://[bad\"\n#EXTINF:2,\na.ts\n\
             #EXT-X-KEY:METHOD=NONE\n#EXTINF:2,\nb.ts\n#EXT-X-ENDLIST\n"
        ));
        assert_eq!(m.check(), Err(HlsError::Encrypted), "{method}");
    }
    let clear = media("#EXTM3U\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:2,\na.ts\n#EXT-X-ENDLIST\n");
    assert_eq!(clear.check(), Ok(()));
    assert_eq!(
        read(
            "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k\"\n\
             #EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n"
        ),
        Err(HlsError::Encrypted)
    );
}

#[test]
fn hostile_text() {
    for not in ["", "<!doctype html><p>#EXTM3U", "#EXTM3Ux\n", "hello"] {
        assert_eq!(read(not), Err(HlsError::NotAPlaylist), "{not:?}");
    }
    let malformed = [
        "#EXTM3U\n#EXTINF:2,\nfile:///etc/passwd\n",
        "#EXTM3U\n#EXTINF:2,\ndata:text/plain,x\n",
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nftp://e.test/v.m3u8\n",
        "#EXTM3U\n#EXT-X-MAP:URI=\"javascript:1\"\n#EXTINF:2,\na.ts\n",
        "#EXTM3U\nstray.ts\n",
        "#EXTM3U\n#EXTINF:NaN,\na.ts\n",
        "#EXTM3U\n#EXTINF:-1,\na.ts\n",
        "#EXTM3U\n#EXTINF:1e99,\na.ts\n",
        "#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:10\na.ts\n",
        "#EXTM3U\n#EXTINF:1,\n#EXT-X-BYTERANGE:2@18446744073709551615\na.ts\n",
        "#EXTM3U\n#EXT-X-DEFINE:NAME=\"a\",VALUE=\"b\"\n",
        "#EXTM3U\n#EXT-X-MAP:URI=\"i\"\n#EXTINF:1,\na\n#EXT-X-MAP:URI=\"j\"\n#EXTINF:1,\nb\n",
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nv.m3u8\n#EXTINF:1,\na.ts\n",
    ];
    for text in malformed {
        assert!(
            matches!(read(text), Err(HlsError::Malformed(_))),
            "{text:?}: {:?}",
            read(text)
        );
    }
}

#[test]
fn limits() {
    let big = format!("#EXTM3U\n{}", "#\n".repeat(MAX_TEXT / 2 + 1));
    assert_eq!(read(&big), Err(HlsError::TooLarge));
    let many = format!("#EXTM3U\n{}", "#EXTINF:1,\na\n".repeat(MAX_PIECES + 1));
    assert_eq!(read(&many), Err(HlsError::TooLarge));
    let many = format!(
        "#EXTM3U\n{}",
        "#EXT-X-STREAM-INF:BANDWIDTH=1\nv\n".repeat(MAX_VARIANTS + 1)
    );
    assert_eq!(read(&many), Err(HlsError::TooLarge));
    // A long base address times many short lines is not allowed to fill the memory.
    let deep = Url::parse(&format!("https://e.test/{}/x.m3u8", "d/".repeat(3000))).expect("url");
    let text = format!("#EXTM3U\n{}", "#EXTINF:1,\na\n".repeat(20_000));
    assert_eq!(parse(&deep, &text), Err(HlsError::TooLarge));
}

const MASTER: &str = "#EXTM3U\n\
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Deutsch\",LANGUAGE=\"de\",URI=\"de.m3u8\"\n\
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"en.m3u8\"\n\
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"muxed\",NAME=\"Main\",DEFAULT=YES\n\
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s\",NAME=\"x\",URI=\"s.m3u8\"\n\
#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS=\"avc1.4d401e,mp4a.40.2\",AUDIO=\"muxed\"\n\
360.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,FRAME-RATE=29.970,AUDIO=\"a\"\n\
720.m3u8\n\
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,URI=\"i.m3u8\"\n\
#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720,AUDIO=\"a\"\n\
720hi.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=64000,CODECS=\"mp4a.40.2\"\n\
audio-only.m3u8\n";

#[test]
fn master_and_choice() {
    let m = master(MASTER);
    assert_eq!(m.variants.len(), 4);
    assert_eq!(m.audio.len(), 3);
    assert_eq!(
        m.variants[0].codecs.as_deref(),
        Some("avc1.4d401e,mp4a.40.2")
    );
    assert_eq!(m.variants[1].frame_rate, Some(29.970));
    let pick = |h| {
        let c = choose(&m, h).expect("choice");
        (
            c.variant
                .url
                .path()
                .rsplit('/')
                .next()
                .expect("name")
                .to_owned(),
            c.audio.map(|a| a.name.clone()),
        )
    };
    let english = Some("English".to_owned());
    assert_eq!(pick(None), ("720hi.m3u8".into(), english.clone()));
    assert_eq!(pick(Some(1080)), ("720hi.m3u8".into(), english.clone()));
    assert_eq!(pick(Some(720)), ("720hi.m3u8".into(), english));
    assert_eq!(pick(Some(719)), ("360.m3u8".into(), None));
    // Nothing that low: the smallest, never the sound-only one.
    assert_eq!(pick(Some(100)), ("360.m3u8".into(), None));
    assert_eq!(choose(&Master::default(), None), None);
}

#[test]
fn sound_that_plays_everywhere_wins_over_more_bandwidth() {
    let m = master(
        "#EXTM3U\n\
#EXT-X-STREAM-INF:BANDWIDTH=900,CODECS=\"avc1.64001e,mp4a.40.2\",RESOLUTION=640x360\naac.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=1100,CODECS=\"avc1.64001e,ac-3\",RESOLUTION=640x360\ndolby.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=5000,CODECS=\"avc1.64002a,ec-3\",RESOLUTION=1920x1080\nhd.m3u8\n",
    );
    let pick = |h| choose(&m, h).expect("choice").variant.url.path().to_owned();
    assert!(pick(Some(360)).ends_with("/aac.m3u8"));
    assert!(pick(Some(100)).ends_with("/aac.m3u8"));
    // The height asked for still counts first.
    assert!(pick(None).ends_with("/hd.m3u8"));
}

proptest::proptest! {
    #[test]
    fn never_panics(text in "(#EXTM3U\n)?(#EXT[-A-Z]*:?[ -~]{0,40}\n|[ -~]{0,30}\n){0,20}") {
        let _ = read(&text);
    }
}
