//! The small NDM mark (`design/assets/logo/ndm-mark-small.svg`): an N in three parts, for the
//! tray. The bars and both sides of the middle piece stand on whole pixels, so they stay sharp;
//! only the slanted ends are smoothed. A margin keeps it as light as the icons beside it.
//!
//! `design/assets/logo/gen.py` writes the SVGs from the same layout; a test below checks that the
//! files and this code agree.

/// `#18181a`, the mark on light grounds.
pub const INK: [u8; 3] = [0x18, 0x18, 0x1a];
/// `#ededee`, the mark on dark grounds (GNOME's top bar).
pub const LIGHT: [u8; 3] = [0xed, 0xed, 0xee];
/// Sizes the tray offers; the host picks the one that fits its panel.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only the Linux tray offers several
pub const SIZES: [usize; 5] = [16, 22, 24, 32, 48];

/// Where the parts are in a square, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Margin on all sides.
    pub pad: usize,
    /// Width and height of the mark.
    pub size: usize,
    /// Width of each of the two bars.
    pub bar: usize,
    /// Space between a bar and the middle piece.
    pub gap: usize,
}

/// The layout for a square of `s` px.
pub fn layout(s: usize) -> Layout {
    let pad = (s + 4) / 8;
    let size = s - 2 * pad;
    Layout {
        pad,
        size,
        bar: size / 4,
        gap: ((size + 6) / 12).max(1),
    }
}

/// How much of a pixel (0 to 1) the middle piece covers: `x` across it (0 to 1), `y` down from
/// the mark's top, for a mark `n` px high. Its top slants down by a third of the height, and
/// its bottom is parallel to that.
fn piece(x: f32, y: f32, n: f32) -> f32 {
    let top = x * n / 3.;
    let bottom = top + n - n / 3.;
    (bottom.min(y + 1.) - top.max(y)).clamp(0., 1.)
}

/// The mark in `fg` on a transparent square of `s` px (RGBA, row by row).
pub fn rgba(s: usize, fg: [u8; 3]) -> Vec<[u8; 4]> {
    let l = layout(s);
    let mut out = vec![[0u8; 4]; s * s];
    let (a, b) = (l.bar + l.gap, l.size - l.bar - l.gap);
    for y in 0..l.size {
        for x in 0..l.size {
            let cover = if x < l.bar || x >= l.size - l.bar {
                1.
            } else if (a..b).contains(&x) {
                // The mean over a few lines within the pixel.
                let line = |i: u8| {
                    let at = (x - a) as f32 + (f32::from(i) + 0.5) / 8.;
                    piece(at / (b - a) as f32, y as f32, l.size as f32)
                };
                (0..8).map(line).sum::<f32>() / 8.
            } else {
                continue;
            };
            let alpha = (cover * 255.).round() as u8;
            out[(y + l.pad) * s + x + l.pad] = [fg[0], fg[1], fg[2], alpha];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_fit_with_room_between_them() {
        for s in SIZES {
            let l = layout(s);
            assert_eq!(l.size + 2 * l.pad, s);
            assert!(l.pad >= 2 && l.bar >= 3 && l.gap >= 1, "{s}: {l:?}");
            assert!(l.size - 2 * (l.bar + l.gap) >= l.bar, "{s}: {l:?}");
        }
        // Drawn for 32 px, exact at 16 px as well.
        let (a, b) = (layout(32), layout(16));
        assert_eq!(
            (a.pad, a.size, a.bar, a.gap),
            (2 * b.pad, 2 * b.size, 2 * b.bar, 2 * b.gap)
        );
    }

    #[test]
    fn the_checked_in_svgs_match_the_layout() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../design/assets/logo");
        for s in SIZES {
            let file = dir.join(format!("small/ndm-mark-small-{s}.svg"));
            let svg = std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{file:?}: {e}"));
            let Layout {
                pad,
                size,
                bar,
                gap,
            } = layout(s);
            for x in [pad, pad + size - bar] {
                let want =
                    format!("<rect x=\"{x}\" y=\"{pad}\" width=\"{bar}\" height=\"{size}\"/>");
                assert!(svg.contains(&want), "{file:?} lacks {want}");
            }
            let want = format!("<polygon points=\"{},{pad} ", pad + bar + gap);
            assert!(svg.contains(&want), "{file:?} lacks {want}");
        }
    }

    #[test]
    fn bars_are_solid_gaps_and_margin_are_empty() {
        for s in SIZES {
            let l = layout(s);
            let px = rgba(s, LIGHT);
            let alpha = |x: usize, y: usize| px[y * s + x][3];
            for y in 0..s {
                let inside = (l.pad..l.pad + l.size).contains(&y);
                assert_eq!(alpha(0, y), 0, "{s}: margin");
                assert_eq!(alpha(l.pad, y), if inside { 0xff } else { 0 }, "{s}: bar");
                assert_eq!(alpha(l.pad + l.bar, y), 0, "{s}: gap");
            }
            // The middle piece: solid in the middle, slanted at both ends.
            let x = l.pad + l.bar + l.gap;
            assert_eq!(alpha(x, s / 2), 0xff, "{s}");
            assert_eq!(alpha(x, l.pad + l.size - 1), 0, "{s}");
            assert_eq!(alpha(s - 1 - x, l.pad), 0, "{s}");
        }
    }
}
