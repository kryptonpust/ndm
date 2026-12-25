//! Reading DASH manifests (`.mpd`, ISO 23009-1) of videos that have an end, as far as
//! downloading needs it.
//!
//! The answer has the shape the HLS side has: the qualities on offer, and for the one
//! chosen its picture track and, when apart, its sound track.

use roxmltree::{Document, Node, ParsingOptions};
use url::Url;

use crate::playlist::Urls;
use crate::{
    ByteRange, HlsError, Init, MAX_PIECES, MAX_TEXT, MAX_VARIANTS, Master, Media, Piece, Variant,
    bad, choose,
};

/// Most elements, texts and comments in one manifest.
const MAX_NODES: u32 = 200_000;
/// Most attributes of one element: the parser compares each with all before it.
const MAX_ATTRIBUTES: usize = 1000;
/// Most namespace declarations: the parser copies them from element to element.
const MAX_NAMESPACES: usize = 64;
/// Longest time taken for a video, in seconds.
const MAX_SECONDS: f64 = 1e7;
/// Widest number in an address (`$Number%05d$`).
const MAX_WIDTH: usize = 32;

/// What a manifest offers, and the tracks of the quality chosen.
#[derive(Debug, Clone, PartialEq)]
pub struct Dash {
    /// The qualities. Their address is the manifest's, their bandwidth includes the sound.
    pub master: Master,
    /// The picture (for a video without one, the sound).
    pub video: Track,
    /// The sound, when it comes apart.
    pub audio: Option<Track>,
    /// Declared bits per second of the chosen quality.
    pub bandwidth: u64,
}

/// One track of the chosen quality.
#[derive(Debug, Clone, PartialEq)]
pub enum Track {
    /// The manifest names its pieces.
    Pieces(Media),
    /// One whole file: its pieces are in its index, which has to be fetched.
    File(SingleFile),
}

/// A track that is one fragmented MP4 file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleFile {
    /// Where it is.
    pub url: Url,
    /// Where its initialisation section is, if the manifest says.
    pub init: Option<ByteRange>,
    /// Where its `sidx` is, if the manifest says.
    pub index: Option<ByteRange>,
}

fn elements<'a, 'i>(
    node: Node<'a, 'i>,
    name: &'static str,
) -> impl Iterator<Item = Node<'a, 'i>> + use<'a, 'i> {
    node.children()
        .filter(move |c| c.is_element() && c.tag_name().name() == name)
}

fn number<T: std::str::FromStr>(node: Node<'_, '_>, name: &str) -> Result<Option<T>, HlsError> {
    node.attribute(name)
        .map(|v| {
            v.trim()
                .parse()
                .map_err(|_| bad("a number in the manifest is not one"))
        })
        .transpose()
}

/// `PnYnMnDTnHnMnS` in seconds.
fn duration(text: &str) -> Result<f64, HlsError> {
    let wrong = || bad("a time in the manifest is not one");
    let mut rest = text.trim().strip_prefix('P').ok_or_else(wrong)?;
    let mut time = false;
    let mut total = 0.0;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('T') {
            time = true;
            rest = after;
            continue;
        }
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .ok_or_else(wrong)?;
        let value: f64 = rest[..end].parse().map_err(|_| wrong())?;
        let unit = match (time, rest.as_bytes()[end]) {
            (false, b'Y') => 365.0 * 86_400.0,
            (false, b'M') => 30.0 * 86_400.0,
            (false, b'D') => 86_400.0,
            (true, b'H') => 3600.0,
            (true, b'M') => 60.0,
            (true, b'S') => 1.0,
            _ => return Err(wrong()),
        };
        total += value * unit;
        rest = &rest[end + 1..];
    }
    Some(total)
        .filter(|t| (0.0..=MAX_SECONDS).contains(t))
        .ok_or_else(wrong)
}

fn time_attribute(node: Node<'_, '_>, name: &str) -> Result<Option<f64>, HlsError> {
    node.attribute(name).map(duration).transpose()
}

/// `first-last`, both included.
fn range(text: &str) -> Result<ByteRange, HlsError> {
    text.split_once('-')
        .and_then(|(a, b)| {
            let first: u64 = a.trim().parse().ok()?;
            let last: u64 = b.trim().parse().ok()?;
            let len = last.checked_sub(first)?.checked_add(1)?;
            Some(ByteRange { offset: first, len })
        })
        .ok_or_else(|| bad("a byte range makes no sense"))
}

/// What a representation says, itself or through its set.
#[derive(Clone, Copy)]
struct Rep<'a, 'i> {
    set: Node<'a, 'i>,
    node: Node<'a, 'i>,
}

impl<'a> Rep<'a, '_> {
    fn attribute(&self, name: &str) -> Option<&'a str> {
        self.node
            .attribute(name)
            .or_else(|| self.set.attribute(name))
    }

    fn bandwidth(&self) -> u64 {
        self.node
            .attribute("bandwidth")
            .and_then(|b| b.trim().parse().ok())
            .unwrap_or(0)
    }

    /// MP4, the only container the joiner takes (also when nothing is said).
    fn is_mp4(&self) -> bool {
        self.attribute("mimeType")
            .is_none_or(|m| matches!(m.trim(), "video/mp4" | "audio/mp4"))
    }

    /// `video`, `audio`, or something NDM leaves alone (subtitles, thumbnails).
    fn kind(&self) -> Option<&'static str> {
        let said = self
            .set
            .attribute("contentType")
            .or_else(|| {
                self.attribute("mimeType")
                    .and_then(|m| m.split_once('/').map(|(kind, _)| kind))
            })
            .map(str::trim);
        match said {
            Some("video") => Some("video"),
            Some("audio") => Some("audio"),
            Some(_) => None,
            None => match self.attribute("codecs") {
                Some(c) if c.starts_with("mp4a") => Some("audio"),
                Some(c) if c.starts_with("stpp") || c.starts_with("wvtt") => None,
                _ => Some("video"),
            },
        }
    }

    /// Pictures for scrubbing through, not the video.
    fn is_trick_mode(&self) -> bool {
        [self.set, self.node].iter().any(|n| {
            elements(*n, "EssentialProperty").any(|p| {
                p.attribute("schemeIdUri")
                    .is_some_and(|s| s.contains("trickmode"))
            })
        })
    }

    /// How fit a sound track is to be the one taken.
    fn sound_rank(&self, first_language: Option<&str>) -> (bool, u8, bool, u64) {
        let plays_everywhere = self
            .attribute("codecs")
            .is_none_or(|c| c.trim().starts_with("mp4a"));
        let described = elements(self.set, "Accessibility").next().is_some();
        let roles: Vec<_> = elements(self.set, "Role")
            .filter_map(|r| r.attribute("value"))
            .collect();
        let role = match roles.as_slice() {
            _ if described => 0,
            [] => 1,
            r if r.contains(&"main") => 2,
            _ => 0,
        };
        (
            plays_everywhere,
            role,
            self.set.attribute("lang") == first_language,
            self.bandwidth(),
        )
    }
}

/// The segment information of a representation: the elements of its kind from the
/// period down, the nearest first.
struct Segments<'a, 'i> {
    levels: Vec<Node<'a, 'i>>,
}

impl<'a, 'i> Segments<'a, 'i> {
    fn attribute(&self, name: &str) -> Option<&'a str> {
        self.levels.iter().find_map(|n| n.attribute(name))
    }

    fn number(&self, name: &str) -> Result<Option<u64>, HlsError> {
        match self.levels.iter().find(|n| n.has_attribute(name)) {
            Some(n) => number(*n, name),
            None => Ok(None),
        }
    }

    fn child(&self, name: &'static str) -> Option<Node<'a, 'i>> {
        self.levels.iter().find_map(|n| elements(*n, name).next())
    }

    fn timescale(&self) -> Result<u64, HlsError> {
        match self.number("timescale")? {
            Some(0) => Err(bad("a timescale of zero")),
            t => Ok(t.unwrap_or(1)),
        }
    }
}

/// One entry of a list of pieces: its number, its time and its length, in the
/// manifest's units.
type Slot = (u64, u64, u64);

/// The entries of a `SegmentTimeline`. `end`: where the period ends, for a repeat
/// "until the end".
fn timeline(node: Node<'_, '_>, start: u64, end: Option<u64>) -> Result<Vec<Slot>, HlsError> {
    let entries: Vec<_> = elements(node, "S").collect();
    let mut out: Vec<Slot> = Vec::new();
    let (mut time, mut n) = (0u64, start);
    for (i, s) in entries.iter().enumerate() {
        time = number(*s, "t")?.unwrap_or(time);
        n = number(*s, "n")?.unwrap_or(n);
        let d: u64 = number(*s, "d")?
            .filter(|&d| d > 0)
            .ok_or_else(|| bad("a piece has no sensible length"))?;
        let count = match number::<i64>(*s, "r")?.unwrap_or(0) {
            r if r >= 0 => r.unsigned_abs().saturating_add(1),
            _ => {
                let next = match entries.get(i + 1) {
                    Some(next) => number::<u64>(*next, "t")?,
                    None => end,
                };
                let until = next.ok_or_else(|| bad("it does not say where a repeat ends"))?;
                until.saturating_sub(time).div_ceil(d)
            }
        };
        if count > (MAX_PIECES - out.len()) as u64 {
            return Err(HlsError::TooLarge);
        }
        for _ in 0..count {
            out.push((n, time, d));
            time = time
                .checked_add(d)
                .ok_or_else(|| bad("a time is too large"))?;
            n = n
                .checked_add(1)
                .ok_or_else(|| bad("a number is too large"))?;
        }
    }
    Ok(out)
}

/// How many pieces of `d` units fill the period.
fn count_of(seconds: f64, timescale: u64, d: u64) -> Result<u64, HlsError> {
    // A hair less, so that rounding does not invent one more piece.
    let count = (seconds * timescale as f64 / d as f64 - 1e-6).ceil();
    if count > MAX_PIECES as f64 {
        return Err(HlsError::TooLarge);
    }
    Ok(count.max(0.0) as u64)
}

/// The playing time of piece `i` of pieces `d` units long.
fn seconds_of(i: u64, d: u64, timescale: u64, period: Option<f64>) -> f64 {
    let each = d as f64 / timescale as f64;
    period.map_or(each, |p| each.min((p - i as f64 * each).max(0.0)))
}

/// What a `$...$` in a template may stand for.
struct Values<'a> {
    id: &'a str,
    bandwidth: u64,
    number: Option<u64>,
    time: Option<u64>,
}

fn fill(template: &str, v: &Values<'_>) -> Result<String, HlsError> {
    let wrong = || bad("an address template cannot be read");
    let parts: Vec<&str> = template.split('$').collect();
    if parts.len().is_multiple_of(2) {
        return Err(wrong());
    }
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        if i % 2 == 0 {
            out.push_str(part);
        } else if part.is_empty() {
            out.push('$');
        } else {
            let (name, width) = match part.split_once('%') {
                None => (*part, 0),
                Some((name, format)) => {
                    let width = format
                        .strip_prefix('0')
                        .and_then(|f| f.strip_suffix('d'))
                        .and_then(|w| w.parse::<usize>().ok())
                        .filter(|&w| w <= MAX_WIDTH)
                        .ok_or_else(wrong)?;
                    (name, width)
                }
            };
            let n = match name {
                "RepresentationID" if width == 0 => {
                    out.push_str(v.id);
                    None
                }
                "Bandwidth" => Some(v.bandwidth),
                "Number" => Some(v.number.ok_or_else(wrong)?),
                "Time" => Some(v.time.ok_or_else(wrong)?),
                _ => return Err(wrong()),
            };
            if let Some(n) = n {
                out.push_str(&format!("{n:0width$}"));
            }
        }
        // A short template must not become a huge address.
        if out.len() > MAX_TEXT {
            return Err(HlsError::TooLarge);
        }
    }
    Ok(out)
}

struct Reader<'a, 'i> {
    urls: Urls,
    /// The address everything in the period is relative to.
    base: Url,
    period: Node<'a, 'i>,
    /// How long the period plays.
    seconds: Option<f64>,
}

impl<'a, 'i> Reader<'a, 'i> {
    fn base_under(&mut self, base: &Url, node: Node<'_, '_>) -> Result<Url, HlsError> {
        match elements(node, "BaseURL").next() {
            Some(b) => self.urls.join(base, b.text().unwrap_or_default().trim()),
            None => Ok(base.clone()),
        }
    }

    fn media(&self, pieces: Vec<Piece>, init: Init) -> Result<Track, HlsError> {
        if pieces.is_empty() {
            return Err(bad("the manifest names no pieces"));
        }
        Ok(Track::Pieces(Media {
            pieces,
            init: Some(init),
            ended: true,
            encrypted: false,
            discontinuities: 0,
        }))
    }

    /// Everything to be fetched for one representation.
    fn track(&mut self, rep: Rep<'a, 'i>) -> Result<Track, HlsError> {
        let base = self.base.clone();
        let base = self.base_under(&base, rep.set)?;
        let base = self.base_under(&base, rep.node)?;
        let nodes = [rep.node, rep.set, self.period];
        let kinds = ["SegmentTemplate", "SegmentList", "SegmentBase"];
        let kind = nodes
            .iter()
            .find_map(|n| kinds.into_iter().find(|k| elements(*n, k).next().is_some()));
        let segments = Segments {
            levels: kind.map_or_else(Vec::new, |k| {
                nodes
                    .iter()
                    .filter_map(|n| elements(*n, k).next())
                    .collect()
            }),
        };
        match kind {
            Some("SegmentTemplate") => self.template(rep, &base, &segments),
            Some("SegmentList") => self.list(&base, &segments),
            // `SegmentBase`, or only an address: one whole file.
            _ => {
                if elements(rep.node, "BaseURL").next().is_none() {
                    return Err(bad("a quality names neither pieces nor a file"));
                }
                let init = segments
                    .child("Initialization")
                    .and_then(|i| i.attribute("range"))
                    .map(range)
                    .transpose()?;
                let index = segments.attribute("indexRange").map(range).transpose()?;
                Ok(Track::File(SingleFile {
                    url: base,
                    init,
                    index,
                }))
            }
        }
    }

    /// An `Initialization` element: its own address or the base, and its range.
    fn initialization(&mut self, base: &Url, node: Node<'_, '_>) -> Result<Init, HlsError> {
        Ok(Init {
            url: match node.attribute("sourceURL") {
                Some(u) => self.urls.join(base, u)?,
                None => base.clone(),
            },
            byte_range: node.attribute("range").map(range).transpose()?,
        })
    }

    fn template(
        &mut self,
        rep: Rep<'a, 'i>,
        base: &Url,
        segments: &Segments<'a, 'i>,
    ) -> Result<Track, HlsError> {
        let mut values = Values {
            id: rep.node.attribute("id").unwrap_or_default(),
            bandwidth: rep.bandwidth(),
            number: None,
            time: None,
        };
        let init = match segments.attribute("initialization") {
            Some(t) => Init {
                url: self.urls.join(base, &fill(t, &values)?)?,
                byte_range: None,
            },
            None => match segments.child("Initialization") {
                Some(n) => self.initialization(base, n)?,
                None => return Err(HlsError::Unsupported("it has no initialisation section")),
            },
        };
        let media = segments
            .attribute("media")
            .ok_or_else(|| bad("a template without an address"))?;
        let timescale = segments.timescale()?;
        let start = segments.number("startNumber")?.unwrap_or(1);
        // The number of the last piece, if the manifest gives it.
        let last = segments.number("endNumber")?;
        let wanted = |n: u64| last.is_none_or(|l| n <= l);
        let mut pieces = Vec::new();
        let mut add = |urls: &mut Urls, values: &Values<'_>, seconds| {
            let url = urls.join(base, &fill(media, values)?)?;
            pieces.push(Piece {
                url,
                seconds,
                byte_range: None,
            });
            Ok::<_, HlsError>(())
        };
        if let Some(node) = segments.child("SegmentTimeline") {
            let offset = segments.number("presentationTimeOffset")?.unwrap_or(0);
            let end = self
                .seconds
                .map(|s| offset.saturating_add((s * timescale as f64).round() as u64));
            for (n, time, d) in timeline(node, start, end)? {
                if !wanted(n) {
                    break;
                }
                values.number = Some(n);
                values.time = Some(time);
                add(&mut self.urls, &values, d as f64 / timescale as f64)?;
            }
        } else {
            let d = segments
                .number("duration")?
                .filter(|&d| d > 0)
                .ok_or_else(|| bad("it does not say how long the pieces are"))?;
            let listed = last.map(|l| l.saturating_sub(start).saturating_add(1));
            let count = match self.seconds {
                Some(s) => count_of(s, timescale, d)?.min(listed.unwrap_or(u64::MAX)),
                None => listed.ok_or_else(|| bad("it does not say how long the video is"))?,
            };
            if count > MAX_PIECES as u64 {
                return Err(HlsError::TooLarge);
            }
            for i in 0..count {
                let n = start
                    .checked_add(i)
                    .ok_or_else(|| bad("a number is too large"))?;
                values.number = Some(n);
                add(
                    &mut self.urls,
                    &values,
                    seconds_of(i, d, timescale, self.seconds),
                )?;
            }
        }
        self.media(pieces, init)
    }

    fn list(&mut self, base: &Url, segments: &Segments<'a, 'i>) -> Result<Track, HlsError> {
        let init = match segments.child("Initialization") {
            Some(n) => self.initialization(base, n)?,
            None => return Err(HlsError::Unsupported("it has no initialisation section")),
        };
        // The list itself does not inherit entry by entry: the nearest one has them.
        let urls: Vec<_> = segments
            .levels
            .iter()
            .map(|n| elements(*n, "SegmentURL").collect::<Vec<_>>())
            .find(|l| !l.is_empty())
            .unwrap_or_default();
        if urls.len() > MAX_PIECES {
            return Err(HlsError::TooLarge);
        }
        let timescale = segments.timescale()?;
        let lengths = match segments.child("SegmentTimeline") {
            Some(node) => Some(timeline(node, 1, None)?),
            None => None,
        };
        let each = segments.number("duration")?.filter(|&d| d > 0);
        let mut pieces = Vec::new();
        for (i, entry) in urls.iter().enumerate() {
            let seconds = match (&lengths, each) {
                (Some(l), _) => l.get(i).map(|&(_, _, d)| d as f64 / timescale as f64),
                (None, Some(d)) => Some(seconds_of(i as u64, d, timescale, self.seconds)),
                (None, None) => self.seconds.filter(|_| urls.len() == 1),
            }
            .ok_or_else(|| bad("it does not say how long the pieces are"))?;
            pieces.push(Piece {
                url: match entry.attribute("media") {
                    Some(u) => self.urls.join(base, u)?,
                    None => base.clone(),
                },
                seconds,
                byte_range: entry.attribute("mediaRange").map(range).transpose()?,
            });
        }
        self.media(pieces, init)
    }
}

/// The document, if the text is one and is small enough to be read safely.
fn document(text: &str) -> Result<Document<'_>, HlsError> {
    if text.len() > MAX_TEXT {
        return Err(HlsError::TooLarge);
    }
    let crowded = text
        .split('<')
        .any(|tag| tag.bytes().filter(|&b| b == b'=').count() > MAX_ATTRIBUTES);
    if crowded || text.matches("xmlns").count() > MAX_NAMESPACES {
        return Err(HlsError::TooLarge);
    }
    // A DTD, and with it every entity of its own, is refused.
    let options = ParsingOptions {
        nodes_limit: MAX_NODES,
        ..ParsingOptions::default()
    };
    Document::parse_with_options(text, options).map_err(|e| match e {
        roxmltree::Error::NodesLimitReached => HlsError::TooLarge,
        _ if text.contains("<MPD") => bad("the manifest is not valid XML"),
        _ => HlsError::NotAPlaylist,
    })
}

/// Read a manifest that was found at `base`, and take the quality of `height` as
/// [`choose`] does.
pub fn parse(base: &Url, text: &str, height: Option<u32>) -> Result<Dash, HlsError> {
    let doc = document(text.strip_prefix('\u{feff}').unwrap_or(text))?;
    let mpd = doc.root_element();
    if mpd.tag_name().name() != "MPD" {
        return Err(HlsError::NotAPlaylist);
    }
    // Its contents are never looked at.
    if doc
        .descendants()
        .any(|n| n.tag_name().name() == "ContentProtection")
    {
        return Err(HlsError::Encrypted);
    }
    if mpd.attribute("type").is_some_and(|t| t.trim() == "dynamic") {
        return Err(HlsError::Live);
    }
    if doc
        .descendants()
        .any(|n| n.attributes().any(|a| a.name() == "href"))
    {
        return Err(HlsError::Unsupported("parts of its manifest are elsewhere"));
    }

    let periods: Vec<_> = elements(mpd, "Period").collect();
    let mut with_content = periods.iter().enumerate().filter(|(_, p)| {
        elements(**p, "AdaptationSet").any(|a| elements(a, "Representation").next().is_some())
    });
    let (at, period) = with_content
        .next()
        .ok_or_else(|| bad("the manifest offers no video"))?;
    if with_content.next().is_some() {
        return Err(HlsError::SeveralParts);
    }
    let began = time_attribute(*period, "start")?.unwrap_or(0.0);
    let ends = match periods.get(at + 1) {
        Some(next) => time_attribute(*next, "start")?,
        None => None,
    };
    let ends = match ends {
        Some(e) => Some(e),
        None => time_attribute(mpd, "mediaPresentationDuration")?,
    };
    let seconds = time_attribute(*period, "duration")?.or(ends.map(|e| (e - began).max(0.0)));

    let mut video = Vec::new();
    let mut audio = Vec::new();
    // Kinds that are there only in a container NDM cannot join.
    let (mut other_video, mut other_audio) = (false, false);
    for set in elements(*period, "AdaptationSet") {
        for node in elements(set, "Representation") {
            let rep = Rep { set, node };
            let Some(kind) = rep.kind().filter(|_| !rep.is_trick_mode()) else {
                continue;
            };
            let (list, other) = if kind == "video" {
                (&mut video, &mut other_video)
            } else {
                (&mut audio, &mut other_audio)
            };
            if !rep.is_mp4() {
                *other = true;
            } else if list.len() >= MAX_VARIANTS {
                return Err(HlsError::TooLarge);
            } else {
                list.push(rep);
            }
        }
    }
    if (video.is_empty() && other_video) || (audio.is_empty() && other_audio) {
        return Err(HlsError::Unsupported(
            "it comes only in a form (WebM or TS) that NDM cannot put together",
        ));
    }

    let first_language = audio.first().and_then(|r| r.set.attribute("lang"));
    let sound = audio
        .iter()
        .copied()
        .max_by_key(|r| r.sound_rank(first_language));
    // Without a picture the sound is the video.
    let (pictures, sound) = if video.is_empty() {
        (audio, None)
    } else {
        (video, sound)
    };
    let sound_bandwidth = sound.map_or(0, |r| r.bandwidth());
    let master = Master {
        variants: pictures
            .iter()
            .map(|r| Variant {
                url: base.clone(),
                bandwidth: r.bandwidth().saturating_add(sound_bandwidth),
                height: r.attribute("height").and_then(|h| h.trim().parse().ok()),
                width: r.attribute("width").and_then(|w| w.trim().parse().ok()),
                frame_rate: None,
                codecs: r.attribute("codecs").map(str::to_owned),
                audio_group: None,
            })
            .collect(),
        audio: Vec::new(),
    };
    let chosen = choose(&master, height)
        .and_then(|c| {
            let at = master
                .variants
                .iter()
                .position(|v| std::ptr::eq(v, c.variant))?;
            Some((at, c.variant.bandwidth))
        })
        .ok_or_else(|| bad("the manifest offers no video"))?;

    let mut reader = Reader {
        urls: Urls::default(),
        base: base.clone(),
        period: *period,
        seconds,
    };
    let root = reader.base_under(base, mpd)?;
    reader.base = reader.base_under(&root, *period)?;
    let video = reader.track(pictures[chosen.0])?;
    let audio = sound.map(|r| reader.track(r)).transpose()?;
    Ok(Dash {
        master,
        video,
        audio,
        bandwidth: chosen.1,
    })
}
