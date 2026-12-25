//! DASH manifests.
#![allow(missing_docs, clippy::unwrap_used)]

use ndm_hls::dash::{Dash, Track, parse};
use ndm_hls::{ByteRange, HlsError, Media, sidx_pieces, synth};
use proptest::prelude::*;
use url::Url;

fn base() -> Url {
    Url::parse("https://v.example/films/a/manifest.mpd?sig=1").unwrap()
}

/// A static manifest of ten seconds around `period`.
fn mpd(period: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?>\n<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" \
         mediaPresentationDuration=\"PT10S\"><Period>{period}</Period></MPD>"
    )
}

/// A picture set with one quality and `inside` it.
fn one(inside: &str) -> String {
    mpd(&format!(
        "<AdaptationSet mimeType=\"video/mp4\"><Representation id=\"v1\" bandwidth=\"5000\">\
         {inside}</Representation></AdaptationSet>"
    ))
}

fn read(text: &str) -> Result<Dash, HlsError> {
    parse(&base(), text, None)
}

fn pieces(track: &Track) -> &Media {
    match track {
        Track::Pieces(m) => m,
        Track::File(f) => panic!("a file: {f:?}"),
    }
}

/// The addresses of the picture's pieces, after `https://v.example/`.
fn paths(text: &str) -> Vec<String> {
    pieces(&read(text).unwrap().video)
        .pieces
        .iter()
        .map(|p| p.url.as_str()["https://v.example/".len()..].to_owned())
        .collect()
}

#[test]
fn numbered_pieces_by_duration() {
    let text = one(
        "<SegmentTemplate initialization=\"$RepresentationID$/init.mp4\" \
         media=\"$RepresentationID$/$Bandwidth$-$Number%05d$$$.m4s\" duration=\"4000\" \
         timescale=\"1000\" startNumber=\"7\"/>",
    );
    let d = read(&text).unwrap();
    let video = pieces(&d.video);
    assert_eq!(
        video.init.as_ref().unwrap().url.as_str(),
        "https://v.example/films/a/v1/init.mp4"
    );
    assert_eq!(
        paths(&text),
        [7, 8, 9].map(|n| format!("films/a/v1/5000-{n:05}$.m4s"))
    );
    let seconds: Vec<_> = video.pieces.iter().map(|p| p.seconds).collect();
    assert_eq!(seconds, [4.0, 4.0, 2.0]);
    assert!(video.ended && d.audio.is_none());
}

#[test]
fn a_timeline_with_repeats() {
    let text = one(
        "<SegmentTemplate initialization=\"i\" media=\"$Time$-$Number$\" timescale=\"10\">\
         <SegmentTimeline><S t=\"5\" d=\"20\" r=\"1\"/><S d=\"10\" r=\"-1\"/><S t=\"75\" d=\"10\"/>\
         <S d=\"20\" r=\"-1\"/></SegmentTimeline></SegmentTemplate>",
    );
    // To the next entry's time, and at last to the end of the period (100).
    assert_eq!(
        paths(&text),
        ["5-1", "25-2", "45-3", "55-4", "65-5", "75-6", "85-7"].map(|p| format!("films/a/{p}"))
    );
    assert_eq!(pieces(&read(&text).unwrap().video).seconds(), 10.0);
}

#[test]
fn a_list_of_pieces_and_ranges() {
    let text = one("<BaseURL>all.mp4</BaseURL><SegmentList duration=\"5\">\
         <Initialization range=\"0-99\"/><SegmentURL mediaRange=\"100-199\"/>\
         <SegmentURL media=\"other.m4s\"/></SegmentList>");
    let d = read(&text).unwrap();
    let video = pieces(&d.video);
    let init = video.init.as_ref().unwrap();
    assert_eq!(init.url.as_str(), "https://v.example/films/a/all.mp4");
    assert_eq!(
        init.byte_range,
        Some(ByteRange {
            offset: 0,
            len: 100
        })
    );
    assert_eq!(
        video.pieces[0].byte_range,
        Some(ByteRange {
            offset: 100,
            len: 100
        })
    );
    assert_eq!(paths(&text), ["films/a/all.mp4", "films/a/other.m4s"]);
}

#[test]
fn addresses_and_settings_come_from_above() {
    let text = "<MPD mediaPresentationDuration=\"PT0H0M4.0S\"><BaseURL>/cdn/</BaseURL>\
        <Period><BaseURL>p/</BaseURL>\
        <SegmentTemplate timescale=\"2\" duration=\"4\" initialization=\"init-$RepresentationID$\"/>\
        <AdaptationSet contentType=\"video\"><BaseURL>set/</BaseURL>\
        <SegmentTemplate media=\"$Number$.m4s\"/>\
        <Representation id=\"q\"><BaseURL>rep/</BaseURL></Representation>\
        </AdaptationSet></Period></MPD>";
    assert_eq!(paths(text), ["cdn/p/set/rep/1.m4s", "cdn/p/set/rep/2.m4s"]);
}

#[test]
fn one_file() {
    let text = one(
        "<BaseURL>v.mp4</BaseURL><SegmentBase indexRange=\"700-799\">\
         <Initialization range=\"0-699\"/></SegmentBase>",
    );
    let Track::File(f) = read(&text).unwrap().video else {
        panic!("pieces")
    };
    assert_eq!(f.url.as_str(), "https://v.example/films/a/v.mp4");
    assert_eq!(
        f.init,
        Some(ByteRange {
            offset: 0,
            len: 700
        })
    );
    assert_eq!(
        f.index,
        Some(ByteRange {
            offset: 700,
            len: 100
        })
    );

    let index = synth::sidx(10, &[(100, 20), (50, 10)]);
    let after = 700 + index.len() as u64;
    assert_eq!(
        sidx_pieces(&index, 700).unwrap(),
        [
            (
                ByteRange {
                    offset: after,
                    len: 100
                },
                2.0
            ),
            (
                ByteRange {
                    offset: after + 100,
                    len: 50
                },
                1.0
            )
        ]
    );
}

#[test]
fn the_choice_of_quality_and_sound() {
    let rep = |id: &str, extra: &str| format!("<Representation id=\"{id}\" {extra}/>");
    let text = mpd(&format!(
        "<SegmentTemplate duration=\"10\" initialization=\"$RepresentationID$\" media=\"m\"/>\
         <AdaptationSet mimeType=\"video/webm\">{}</AdaptationSet>\
         <AdaptationSet mimeType=\"video/mp4\">{}{}{}</AdaptationSet>\
         <AdaptationSet mimeType=\"audio/mp4\" lang=\"de\">\
         <Role schemeIdUri=\"urn:mpeg:dash:role:2011\" value=\"dub\"/>{}</AdaptationSet>\
         <AdaptationSet mimeType=\"audio/mp4\" lang=\"en\">\
         <Role schemeIdUri=\"urn:mpeg:dash:role:2011\" value=\"main\"/>{}{}{}</AdaptationSet>\
         <AdaptationSet contentType=\"text\" mimeType=\"application/mp4\">{}</AdaptationSet>",
        rep("webm", "height=\"720\" bandwidth=\"9000\""),
        rep(
            "low",
            "height=\"360\" bandwidth=\"100\" codecs=\"avc1.4d401e\""
        ),
        rep(
            "av1",
            "height=\"720\" bandwidth=\"900\" codecs=\"av01.0.05M.08\""
        ),
        rep(
            "avc",
            "height=\"720\" bandwidth=\"500\" codecs=\"avc1.64001f\""
        ),
        rep("german", "bandwidth=\"999\" codecs=\"mp4a.40.2\""),
        rep("dolby", "bandwidth=\"300\" codecs=\"ec-3\""),
        rep("quiet", "bandwidth=\"64\" codecs=\"mp4a.40.2\""),
        rep("aac", "bandwidth=\"128\" codecs=\"mp4a.40.2\""),
        rep("words", ""),
    ));
    let taken = |height| {
        let d = parse(&base(), &text, height).unwrap();
        let name = |t: &Track| pieces(t).init.as_ref().unwrap().url.path().to_owned();
        (name(&d.video), name(d.audio.as_ref().unwrap()), d.bandwidth)
    };
    let at = |v: &str, bandwidth| {
        (
            format!("/films/a/{v}"),
            "/films/a/aac".to_owned(),
            bandwidth,
        )
    };
    assert_eq!(taken(None), at("avc", 628));
    assert_eq!(taken(Some(480)), at("low", 228));
    assert_eq!(taken(Some(100)), at("low", 228));
    assert_eq!(read(&text).unwrap().master.variants.len(), 3);
}

#[test]
fn what_is_refused() {
    let template = "<SegmentTemplate duration=\"2\" initialization=\"i\" media=\"$Number$\"/>";
    for protected in [
        one(&format!("<ContentProtection/>{template}")),
        mpd(&format!(
            "<AdaptationSet><ContentProtection schemeIdUri=\"urn:uuid:x\"/>\
             <Representation>{template}</Representation></AdaptationSet>"
        )),
    ] {
        assert_eq!(read(&protected), Err(HlsError::Encrypted));
    }
    let good = one(template);
    assert_eq!(paths(&good).len(), 5);
    let live = good.replace("type=\"static\"", "type=\"dynamic\"");
    assert_eq!(read(&live), Err(HlsError::Live));
    let two = good.replace("</Period>", &format!("</Period><Period><AdaptationSet><Representation>{template}</Representation></AdaptationSet></Period>"));
    assert_eq!(read(&two), Err(HlsError::SeveralParts));
    // A period with nothing in it does not count.
    let empty = good.replace("</Period>", "</Period><Period/>");
    assert!(read(&empty).is_ok());
    let webm = good.replace("video/mp4", "video/webm");
    assert!(matches!(read(&webm), Err(HlsError::Unsupported(w)) if w.contains("WebM")));
    let file = good.replace(
        template,
        "<SegmentTemplate media=\"$Number$\" duration=\"2\"/>",
    );
    assert!(matches!(read(&file), Err(HlsError::Unsupported(_))));

    for no_manifest in [
        "<!doctype html><title>Sign in</title>",
        "<html>",
        "<html></html>",
        "nothing",
    ] {
        assert_eq!(
            read(no_manifest),
            Err(HlsError::NotAPlaylist),
            "{no_manifest}"
        );
    }
    // Entities of its own, which could grow without end or name files.
    let bomb = "<?xml version=\"1.0\"?><!DOCTYPE MPD [<!ENTITY a \"aaaaaaaaaa\">\
        <!ENTITY b \"&a;&a;&a;&a;&a;&a;&a;&a;\">]><MPD>&b;</MPD>";
    assert!(read(bomb).is_err());
    let outside = good.replace("$Number$", "file:///etc/passwd");
    assert!(matches!(read(&outside), Err(HlsError::Malformed(_))));
}

#[test]
fn limits() {
    let timeline = |s: &str| {
        one(&format!(
            "<SegmentTemplate initialization=\"i\" media=\"$Number$\">\
             <SegmentTimeline>{s}</SegmentTimeline></SegmentTemplate>"
        ))
    };
    for text in [
        timeline("<S d=\"1\" r=\"9999999999\"/>"),
        timeline("<S d=\"1\" r=\"49999\"/><S d=\"1\"/>"),
        timeline("<S d=\"1\" r=\"-1\"/>").replace("PT10S", "P100D"),
        one(
            "<SegmentTemplate initialization=\"i\" media=\"$Number$\" duration=\"1\" \
             timescale=\"1000000000\"/>",
        ),
        one(
            "<SegmentTemplate initialization=\"i\" media=\"$Number%0999999999d$\" \
             duration=\"2\"/>",
        ),
        format!("<MPD {}/>", "a=\"\" ".repeat(2000)),
        format!("<MPD>{}</MPD>", "<a/>".repeat(300_000)),
        format!("<MPD>{}</MPD>", "<a xmlns:b=\"c\"/>".repeat(100)),
    ] {
        assert!(read(&text).is_err());
    }
    // Deep nesting is read without running out of stack.
    let deep = format!(
        "<MPD>{}{}</MPD>",
        "<a>".repeat(100_000),
        "</a>".repeat(100_000)
    );
    assert!(read(&deep).is_err());
    for time in ["P", "PT1X", "1H", "PT-1S", "PT1e999S", "P999999999Y"] {
        let text = one("<SegmentTemplate initialization=\"i\" media=\"m\" duration=\"1\"/>")
            .replace("PT10S", time);
        // `P` alone is no time at all, which is as good as zero.
        assert!(read(&text).is_err(), "{time}");
    }
}

/// Words a manifest is made of, so that random input gets past the first check.
fn scraps() -> impl Strategy<Value = String> {
    let words = prop::sample::select(vec![
        "<Period>",
        "</Period>",
        "<Period duration=\"PT5S\">",
        "<AdaptationSet>",
        "</AdaptationSet>",
        "<Representation id=\"a\" bandwidth=\"18446744073709551615\">",
        "</Representation>",
        "<BaseURL>../x/</BaseURL>",
        "<SegmentTemplate media=\"$Number%03d$-$Time$\" initialization=\"i\" duration=\"3\">",
        "<SegmentTemplate media=\"$\" timescale=\"18446744073709551615\">",
        "</SegmentTemplate>",
        "<SegmentTimeline>",
        "<S t=\"18446744073709551615\" d=\"18446744073709551615\" r=\"-1\"/>",
        "<S d=\"3\" r=\"5\" n=\"18446744073709551615\"/>",
        "</SegmentTimeline>",
        "<SegmentList duration=\"0\">",
        "</SegmentList>",
        "<SegmentURL mediaRange=\"5-18446744073709551615\"/>",
        "<SegmentBase indexRange=\"0-18446744073709551615\"/>",
        "<Initialization range=\"9-1\"/>",
    ]);
    prop::collection::vec(words, 0..30).prop_map(|w| {
        format!(
            "<MPD mediaPresentationDuration=\"PT9S\">{}</MPD>",
            w.concat()
        )
    })
}

proptest! {
    #[test]
    fn manifests_never_panic(text in prop_oneof![scraps(), "<MPD>.{0,200}</MPD>", ".{0,200}"]) {
        let _ = read(&text);
    }

    #[test]
    fn well_formed_scraps_never_panic(
        inside in prop::collection::vec(prop::sample::select(vec![
            "<BaseURL>a/</BaseURL>",
            "<SegmentTemplate media=\"$Number$\" initialization=\"i\" duration=\"18446744073709551615\"/>",
            "<SegmentTemplate media=\"$Time$\" initialization=\"i\" startNumber=\"18446744073709551615\" duration=\"1\"/>",
            "<SegmentTemplate media=\"$Time$\" initialization=\"i\"><SegmentTimeline><S t=\"18446744073709551000\" d=\"999\" r=\"3\"/></SegmentTimeline></SegmentTemplate>",
            "<SegmentList><Initialization/><SegmentURL mediaRange=\"0-18446744073709551615\"/></SegmentList>",
            "<SegmentBase indexRange=\"3-9\"/>",
        ]), 0..5),
    ) {
        let _ = read(&one(&inside.concat()));
    }

    #[test]
    fn indexes_never_panic(data in prop::collection::vec(any::<u8>(), 0..200), at in any::<u64>()) {
        let _ = sidx_pieces(&data, at);
        let _ = ndm_hls::file_layout(&data);
        let mut sidx = synth::sidx(1, &[(1, 1)]);
        sidx.truncate(8 + data.len().min(30));
        sidx.extend(&data);
        let size = (sidx.len() as u32).to_be_bytes();
        sidx[..4].copy_from_slice(&size);
        let _ = sidx_pieces(&sidx, at);
    }
}
