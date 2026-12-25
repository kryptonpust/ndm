//! Reading `.m3u8` playlists (RFC 8216), as far as downloading needs it.

use url::Url;

use crate::{HlsError, bad};

/// Most bytes of playlist text read.
pub const MAX_TEXT: usize = 8 << 20;
/// Most pieces in one media playlist.
pub const MAX_PIECES: usize = 50_000;
/// Most variants (and, separately, sound renditions) in one master playlist.
pub const MAX_VARIANTS: usize = 200;
/// Longest address taken.
const MAX_URL: usize = 8192;
/// Most bytes of addresses one playlist may resolve to (a long base address times
/// many pieces would otherwise multiply a small text into a lot of memory).
const MAX_URL_TOTAL: usize = 32 << 20;

/// `len` bytes of a resource from `offset` on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    /// First byte.
    pub offset: u64,
    /// How many.
    pub len: u64,
}

/// One piece of the video.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    /// Where it is.
    pub url: Url,
    /// How long it plays.
    pub seconds: f64,
    /// Which part of the resource, if not all of it.
    pub byte_range: Option<ByteRange>,
}

/// The initialisation section of MP4 pieces (`EXT-X-MAP`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Init {
    /// Where it is.
    pub url: Url,
    /// Which part of the resource, if not all of it.
    pub byte_range: Option<ByteRange>,
}

/// A media playlist: the pieces of one stream.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Media {
    /// In playing order.
    pub pieces: Vec<Piece>,
    /// Present for MP4 pieces.
    pub init: Option<Init>,
    /// The list is complete (`EXT-X-ENDLIST`, or declared `VOD`).
    pub ended: bool,
    /// Some key other than `NONE` is named.
    pub encrypted: bool,
    /// How many `EXT-X-DISCONTINUITY` marks there are.
    pub discontinuities: u32,
}

impl Media {
    /// Playing time of all pieces.
    pub fn seconds(&self) -> f64 {
        self.pieces.iter().map(|p| p.seconds).sum()
    }

    /// Whether NDM can take it.
    pub fn check(&self) -> Result<(), HlsError> {
        if self.encrypted {
            Err(HlsError::Encrypted)
        } else if !self.ended {
            Err(HlsError::Live)
        } else if self.pieces.is_empty() {
            Err(bad("the playlist has no pieces"))
        } else {
            Ok(())
        }
    }
}

/// One quality of a master playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    /// Its media playlist.
    pub url: Url,
    /// Declared peak bits per second.
    pub bandwidth: u64,
    /// Picture height.
    pub height: Option<u32>,
    /// Picture width.
    pub width: Option<u32>,
    /// Pictures per second.
    pub frame_rate: Option<f64>,
    /// The `CODECS` attribute.
    pub codecs: Option<String>,
    /// The sound renditions that go with it.
    pub audio_group: Option<String>,
}

/// A sound rendition (`EXT-X-MEDIA:TYPE=AUDIO`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Audio {
    /// `GROUP-ID`.
    pub group: String,
    /// Its media playlist; none: the sound is inside the variant's pieces.
    pub url: Option<Url>,
    /// `NAME`.
    pub name: String,
    /// `LANGUAGE`.
    pub language: Option<String>,
    /// `DEFAULT=YES`.
    pub default: bool,
}

/// A master playlist: the qualities on offer.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Master {
    /// The qualities.
    pub variants: Vec<Variant>,
    /// The sound renditions.
    pub audio: Vec<Audio>,
}

/// Either kind of playlist.
#[derive(Debug, Clone, PartialEq)]
pub enum Playlist {
    /// Names other playlists.
    Master(Master),
    /// Names pieces.
    Media(Media),
}

impl Variant {
    /// H.264 and AAC (or nothing said): what every phone and player can play. Dolby sound,
    /// for one, stays silent on many.
    fn is_common(&self) -> bool {
        self.codecs.as_deref().is_none_or(|c| {
            c.split(',').map(str::trim).all(|c| {
                ["avc1", "avc3", "mp4a"]
                    .iter()
                    .any(|known| c.starts_with(known))
            })
        })
    }
}

/// The quality to take.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Choice<'a> {
    /// The picture.
    pub variant: &'a Variant,
    /// The sound, when it has a playlist of its own.
    pub audio: Option<&'a Audio>,
}

/// The best variant no higher than `height` (none: the best), or the smallest if all
/// are higher; of equal heights one that plays everywhere, then the one with the most
/// bandwidth. `None` without variants.
pub fn choose(master: &Master, height: Option<u32>) -> Option<Choice<'_>> {
    // Variants without a picture size (often sound only) count only if none has one.
    let any_sized = master.variants.iter().any(|v| v.height.is_some());
    let usable = || {
        master
            .variants
            .iter()
            .filter(move |v| !any_sized || v.height.is_some())
    };
    let rank = |v: &&Variant| (v.height.unwrap_or(0), v.is_common(), v.bandwidth);
    let within = usable()
        .filter(|v| height.is_none_or(|h| v.height.unwrap_or(0) <= h))
        .max_by_key(rank);
    let variant = within.or_else(|| {
        usable().min_by_key(|v| {
            let best_first = std::cmp::Reverse((v.is_common(), v.bandwidth));
            (v.height.unwrap_or(0), best_first)
        })
    })?;
    let audio = variant.audio_group.as_ref().and_then(|g| {
        let mut group = master.audio.iter().filter(|a| a.group == *g);
        let first = group.clone().next();
        group.find(|a| a.default).or(first)
    });
    Some(Choice {
        variant,
        audio: audio.filter(|a| a.url.is_some()),
    })
}

/// Turns the addresses of one playlist or manifest into URLs, within the limits.
#[derive(Default)]
pub(crate) struct Urls {
    total: usize,
}

impl Urls {
    pub(crate) fn join(&mut self, base: &Url, text: &str) -> Result<Url, HlsError> {
        if text.len() > MAX_URL {
            return Err(HlsError::TooLarge);
        }
        let url = base
            .join(text)
            .map_err(|_| bad("an address in the playlist is not valid"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(bad("an address in the playlist is not http or https"));
        }
        // What was asked for over https (with a login, it may be) stays there.
        if base.scheme() == "https" && url.scheme() == "http" {
            return Err(HlsError::Unprotected);
        }
        self.total = self.total.saturating_add(url.as_str().len());
        if url.as_str().len() > MAX_URL || self.total > MAX_URL_TOTAL {
            return Err(HlsError::TooLarge);
        }
        Ok(url)
    }
}

/// `NAME=VALUE,NAME="VALUE, with commas"`.
fn attributes(text: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some((name, after)) = rest.split_once('=') {
        let (value, next) = match after.strip_prefix('"') {
            Some(q) => {
                let (value, tail) = q.split_once('"').unwrap_or((q, ""));
                (value, tail.split_once(',').map_or("", |(_, n)| n))
            }
            None => after.split_once(',').unwrap_or((after, "")),
        };
        out.push((name.trim(), value));
        rest = next;
        // No playlist has this many; do not collect millions.
        if out.len() >= 64 {
            break;
        }
    }
    out
}

fn attribute<'a>(attrs: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    attrs.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

/// `n` or `n@offset`.
fn byte_range(text: &str) -> Result<(u64, Option<u64>), HlsError> {
    let (len, offset) = match text.split_once('@') {
        Some((l, o)) => (l, Some(o)),
        None => (text, None),
    };
    let number = |t: &str| {
        t.trim()
            .parse::<u64>()
            .map_err(|_| bad("a byte range is not a number"))
    };
    let len = number(len)?;
    let offset = offset.map(number).transpose()?;
    if len == 0 || offset.unwrap_or(0).checked_add(len).is_none() {
        return Err(bad("a byte range makes no sense"));
    }
    Ok((len, offset))
}

fn seconds(text: &str) -> Result<f64, HlsError> {
    let number = text.split(',').next().unwrap_or_default().trim();
    number
        .parse::<f64>()
        .ok()
        .filter(|s| (0.0..=86_400.0).contains(s))
        .ok_or_else(|| bad("a piece has no sensible length"))
}

/// A key or session key that asks for decryption. Its address is not looked at.
fn is_key(attrs: &str) -> bool {
    attribute(&attributes(attrs), "METHOD").is_none_or(|m| !m.trim().eq_ignore_ascii_case("NONE"))
}

/// Read a playlist that was found at `base`.
///
/// A master playlist that declares a session key is [`HlsError::Encrypted`]; a media
/// playlist says so in [`Media::encrypted`].
pub fn parse(base: &Url, text: &str) -> Result<Playlist, HlsError> {
    if text.len() > MAX_TEXT {
        return Err(HlsError::TooLarge);
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next() != Some("#EXTM3U") {
        return Err(HlsError::NotAPlaylist);
    }
    let mut urls = Urls::default();
    let mut master = Master::default();
    let mut media = Media::default();
    let mut is_master = false;
    // What the tags before an address line said about it.
    let mut stream: Option<Variant> = None;
    let mut length: Option<f64> = None;
    let mut range: Option<(u64, Option<u64>)> = None;
    // The end of the previous byte range, for a range without an offset.
    let mut previous: Option<(Url, u64)> = None;
    let mut session_key = false;

    for line in lines {
        let Some(tag) = line.strip_prefix('#') else {
            if let Some(mut v) = stream.take() {
                if master.variants.len() >= MAX_VARIANTS {
                    return Err(HlsError::TooLarge);
                }
                v.url = urls.join(base, line)?;
                master.variants.push(v);
            } else {
                let seconds = length
                    .take()
                    .ok_or_else(|| bad("an address without a length or a quality"))?;
                if media.pieces.len() >= MAX_PIECES {
                    return Err(HlsError::TooLarge);
                }
                let url = urls.join(base, line)?;
                let byte_range = match range.take() {
                    None => None,
                    Some((len, offset)) => {
                        let offset = match (offset, &previous) {
                            (Some(o), _) => o,
                            (None, Some((u, end))) if *u == url => *end,
                            _ => return Err(bad("a byte range does not say where it starts")),
                        };
                        let end = offset
                            .checked_add(len)
                            .ok_or_else(|| bad("a byte range makes no sense"))?;
                        previous = Some((url.clone(), end));
                        Some(ByteRange { offset, len })
                    }
                };
                media.pieces.push(Piece {
                    url,
                    seconds,
                    byte_range,
                });
            }
            continue;
        };
        let (name, value) = tag.split_once(':').unwrap_or((tag, ""));
        match name {
            "EXT-X-STREAM-INF" => {
                is_master = true;
                let a = attributes(value);
                let (width, height) = attribute(&a, "RESOLUTION")
                    .and_then(|r| r.split_once(['x', 'X']))
                    .map_or((None, None), |(w, h)| {
                        (w.trim().parse().ok(), h.trim().parse().ok())
                    });
                stream = Some(Variant {
                    url: base.clone(),
                    bandwidth: attribute(&a, "BANDWIDTH")
                        .and_then(|b| b.trim().parse().ok())
                        .unwrap_or(0),
                    height,
                    width,
                    frame_rate: attribute(&a, "FRAME-RATE")
                        .and_then(|f| f.trim().parse::<f64>().ok())
                        .filter(|f| f.is_finite() && *f > 0.0),
                    codecs: attribute(&a, "CODECS").map(str::to_owned),
                    audio_group: attribute(&a, "AUDIO").map(str::to_owned),
                });
            }
            "EXT-X-MEDIA" => {
                is_master = true;
                let a = attributes(value);
                if attribute(&a, "TYPE") != Some("AUDIO") {
                    continue;
                }
                if master.audio.len() >= MAX_VARIANTS {
                    return Err(HlsError::TooLarge);
                }
                master.audio.push(Audio {
                    group: attribute(&a, "GROUP-ID").unwrap_or_default().to_owned(),
                    url: attribute(&a, "URI")
                        .map(|u| urls.join(base, u))
                        .transpose()?,
                    name: attribute(&a, "NAME").unwrap_or_default().to_owned(),
                    language: attribute(&a, "LANGUAGE").map(str::to_owned),
                    default: attribute(&a, "DEFAULT") == Some("YES"),
                });
            }
            "EXTINF" => length = Some(seconds(value)?),
            "EXT-X-BYTERANGE" => range = Some(byte_range(value)?),
            "EXT-X-MAP" => {
                let a = attributes(value);
                let uri = attribute(&a, "URI").ok_or_else(|| bad("EXT-X-MAP names nothing"))?;
                let byte_range =
                    attribute(&a, "BYTERANGE")
                        .map(byte_range)
                        .transpose()?
                        .map(|(len, offset)| ByteRange {
                            offset: offset.unwrap_or(0),
                            len,
                        });
                let init = Init {
                    url: urls.join(base, uri)?,
                    byte_range,
                };
                // One file has one of these.
                match &media.init {
                    Some(old) if *old != init => {
                        return Err(bad("the video changes its format part way"));
                    }
                    None if !media.pieces.is_empty() => {
                        return Err(bad("the video changes its format part way"));
                    }
                    _ => media.init = Some(init),
                }
            }
            "EXT-X-KEY" => media.encrypted |= is_key(value),
            "EXT-X-SESSION-KEY" => session_key |= is_key(value),
            "EXT-X-ENDLIST" => media.ended = true,
            "EXT-X-PLAYLIST-TYPE" => media.ended |= value.trim() == "VOD",
            "EXT-X-DISCONTINUITY" => media.discontinuities += 1,
            "EXT-X-DEFINE" => return Err(bad("the playlist uses variables")),
            _ => {}
        }
    }

    let has_pieces = !media.pieces.is_empty();
    if is_master {
        if has_pieces {
            return Err(bad("the playlist mixes qualities and pieces"));
        }
        if session_key {
            return Err(HlsError::Encrypted);
        }
        if master.variants.is_empty() {
            return Err(bad("the playlist offers no quality"));
        }
        Ok(Playlist::Master(master))
    } else {
        media.encrypted |= session_key;
        Ok(Playlist::Media(media))
    }
}
