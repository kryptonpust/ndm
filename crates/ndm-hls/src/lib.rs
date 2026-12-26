//! Videos sent in pieces (HLS, DASH): reading playlists and manifests and joining MP4
//! tracks.
//!
//! Pure: no network, no files, no other program. Everything given to it comes from
//! the network and is not trusted: sizes are limited, every offset is checked, and
//! bad input is an [`HlsError`], never a panic.
//!
//! Decryption is deliberately absent. An encrypted video is reported as such, and
//! the address of its key or licence is never even read.

pub mod dash;

mod files;
mod mp4;
mod playlist;
#[cfg(feature = "synth")]
pub mod synth;

pub use files::{JoinError, join_files};
pub use mp4::{
    FileLayout, Joiner, Rewrite, Side, check_init, file_layout, join_init, join_init_lasting,
    rewrite_fragment, sidx_pieces,
};
pub use playlist::{
    Audio, ByteRange, Choice, Init, MAX_PIECES, MAX_TEXT, MAX_VARIANTS, Master, Media, Piece,
    Playlist, Variant, choose, parse,
};

/// Why a video cannot be taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HlsError {
    /// The text is no playlist at all (a web page, for example).
    #[error("this is not a video playlist")]
    NotAPlaylist,
    /// The pieces are encrypted.
    #[error("this video is encrypted, and NDM does not take encrypted videos")]
    Encrypted,
    /// A broadcast without an end.
    #[error("this is a live broadcast; NDM can only take a video that has an end")]
    Live,
    /// Picture and sound come apart in a form that NDM cannot put together.
    #[error("this video sends its sound apart from the picture, which NDM cannot put together yet")]
    SeparateSoundInTs,
    /// A DASH video with more than one period.
    #[error("this video is in several parts (periods), which NDM cannot put together yet")]
    SeveralParts,
    /// Built in a way NDM does not take.
    #[error("NDM cannot take this video: {0}")]
    Unsupported(&'static str),
    /// A list read over https names an address without it.
    #[error("this video is protected (https) but names an unprotected (http) address")]
    Unprotected,
    /// Beyond one of the limits.
    #[error("this video is larger than NDM accepts")]
    TooLarge,
    /// Broken, or built in a way NDM does not know.
    #[error("this video cannot be read: {0}")]
    Malformed(String),
}

pub(crate) fn bad(what: &str) -> HlsError {
    HlsError::Malformed(what.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_protected_list_names_no_unprotected_address() {
        let base = url::Url::parse("https://example.com/v/list").expect("url");
        for text in [
            "#EXTM3U\n#EXTINF:1,\nhttp://example.com/1.ts\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-MAP:URI=\"http://example.com/i\"\n#EXTINF:1,\n1.m4s\n#EXT-X-ENDLIST\n",
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nhttp://example.com/a.m3u8\n",
        ] {
            assert_eq!(parse(&base, text), Err(HlsError::Unprotected), "{text}");
        }
        let mpd = "<MPD type=\"static\" mediaPresentationDuration=\"PT1S\"><Period>\
            <BaseURL>http://example.com/</BaseURL>\
            <AdaptationSet mimeType=\"video/mp4\"><Representation id=\"v\" bandwidth=\"1\">\
            <SegmentList duration=\"1\"><SegmentURL media=\"1.m4s\"/></SegmentList>\
            </Representation></AdaptationSet></Period></MPD>";
        assert!(matches!(
            dash::parse(&base, mpd, None),
            Err(HlsError::Unprotected)
        ));
        // From a plain list it is fine, and the other way round always.
        let plain = url::Url::parse("http://example.com/v/list").expect("url");
        let text = "#EXTM3U\n#EXTINF:1,\nhttps://example.com/1.ts\n#EXT-X-ENDLIST\n";
        assert!(parse(&plain, text).is_ok());
    }
}
